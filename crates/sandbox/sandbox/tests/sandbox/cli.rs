#![allow(clippy::unwrap_used, clippy::expect_used)]

use clap::{CommandFactory, FromArgMatches};
use serde_json::{Value, json};
use wrapt_sandbox::{
    cli::{Command, LocalCommand, Scope, parse_plane, run},
    local::{LocalConfig, LocalProvider, config::PlaneRole, docker::DockerOps},
    provider::{ClientToken, SandboxError, SandboxProvider},
    testing::fake_docker::FakeDocker,
};

/// The libtest name of a test of this file: its module path without the crate root, then the
/// function name. The test binary is re-run with `--exact <name>` for the child cases below.
fn exact_name(function: &str) -> String {
    match module_path!().split_once("::") {
        Some((_, module)) => format!("{module}::{function}"),
        None => function.to_owned(),
    }
}

/// Asserts that a re-run of this binary ran exactly one test: a wrong `--exact` name runs none and
/// would otherwise pass unnoticed.
fn assert_ran_one_test(stdout: &str, name: &str) {
    assert!(
        stdout.contains("running 1 test\n") && stdout.contains("1 passed"),
        "the child did not run exactly one test (`{name}`):\n{stdout}"
    );
}

fn command(args: &[&str]) -> Command {
    // Isolate defaults from the developer's environment without mutating the
    // process environment (which is unsafe in Rust 2024).
    let mut parser = Command::command();
    for name in [
        "docker_host",
        "image_repository",
        "domain",
        "core_url",
        "plane",
        "max_running",
        "thread_memory_cap_mib",
    ] {
        parser = parser.mut_arg(name, |arg| arg.env(None::<&str>));
    }
    let mut argv = vec![
        "wrapt-sandbox",
        "--docker-host",
        "unix:///tmp/threads-test.sock",
        "local",
    ];
    argv.extend_from_slice(args);
    Command::from_arg_matches(&parser.try_get_matches_from(argv).unwrap()).unwrap()
}

async fn execute(docker: &FakeDocker, args: &[&str]) -> Value {
    let mut out = Vec::new();
    run(command(args), docker.clone(), &mut out).await.unwrap();
    serde_json::from_slice(&out).unwrap()
}

#[test]
fn parses_sizes_channels_thread_keys_and_global_options() {
    for size in ["2x8", "4x16", "8x32", "16x64"] {
        let parsed = command(&[
            "start",
            "--sandbox",
            "demo",
            "--thread",
            "TH-42",
            "--size",
            size,
            "--channel",
            "canary",
            "--plane",
            "workplace-mirror",
        ]);
        let Scope::Local {
            command:
                LocalCommand::Start {
                    sandbox,
                    thread,
                    size: actual,
                    channel,
                    ..
                },
        } = parsed.command
        else {
            panic!("expected start")
        };
        assert_eq!(sandbox.as_str(), "demo");
        assert_eq!(thread.unwrap().as_str(), "TH-42");
        assert_eq!(actual.to_string(), size);
        assert_eq!(channel.to_string(), "canary");
        assert_eq!(parsed.plane.0, parse_plane("workplace-mirror").unwrap());
    }
    for (flag, value) in [
        ("--size", "3x12"),
        ("--channel", "nightly"),
        ("--thread", "th-42"),
        ("--sandbox", "../demo"),
        ("--plane", "unknown"),
    ] {
        assert!(
            Command::try_parse_from([
                "wrapt-sandbox",
                "--docker-host",
                "unix:///tmp/test.sock",
                "local",
                "start",
                "--sandbox",
                "demo",
                flag,
                value
            ])
            .is_err()
        );
    }
}

struct TestCa(std::path::PathBuf);

impl TestCa {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "wrapt-tunnel-ca-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        wrapt_tunnel_api::TunnelCa::generate("2026-10-25T00:00:00Z".parse().unwrap())
            .unwrap()
            .write_dir(&path)
            .unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TestCa {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn tunnel_files(
    docker: &FakeDocker,
    machine: &str,
) -> std::collections::BTreeMap<String, Vec<u8>> {
    use wrapt_sandbox::{
        local::guest::GuestOp, provider::RuntimeOwner, testing::fake_docker::DockerCall,
    };
    let mut files = std::collections::BTreeMap::new();
    for call in docker.calls().await {
        if let DockerCall::Exec {
            container,
            op: GuestOp::PutFile { path, owner, mode },
            stdin,
        } = call
            && container == machine
        {
            assert_eq!(owner, RuntimeOwner::Root);
            assert_eq!(mode, 0o600, "{path}");
            assert!(files.insert(path, stdin.unwrap().to_vec()).is_none());
        }
    }
    files
}

fn certificate_der(pem: &[u8]) -> Vec<u8> {
    let pem = std::str::from_utf8(pem).unwrap();
    let body = pem.split("-----").nth(2).unwrap();
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut accumulator = 0_u32;
    let mut bits = 0;
    let mut der = vec![];
    for byte in body
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'=')
    {
        let value = u32::try_from(
            alphabet
                .iter()
                .position(|candidate| *candidate == byte)
                .unwrap(),
        )
        .unwrap();
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            der.push(u8::try_from((accumulator >> bits) & 255).unwrap());
        }
    }
    der
}

async fn assert_tunnel_delivery(docker: &FakeDocker, started: &Value, ca: &TestCa) -> Vec<u8> {
    let machine = started["machine"]["id"].as_str().unwrap();
    let files = tunnel_files(docker, machine).await;
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        [
            "/run/wrapt/tunnel/ca.pem",
            "/run/wrapt/tunnel/cert.pem",
            "/run/wrapt/tunnel/key.pem"
        ]
    );
    assert_eq!(
        files["/run/wrapt/tunnel/ca.pem"],
        std::fs::read(ca.0.join("ca.pem")).unwrap()
    );
    let certificate = &files["/run/wrapt/tunnel/cert.pem"];
    let identity = wrapt_tunnel_api::identity_from_cert_der(&certificate_der(certificate)).unwrap();
    assert_eq!(identity.sandbox_id, "demo");
    assert_eq!(identity.thread_key, "TH-42");
    assert_eq!(identity.machine_id, machine);
    assert!(
        std::str::from_utf8(&files["/run/wrapt/tunnel/key.pem"])
            .unwrap()
            .starts_with("-----BEGIN PRIVATE KEY-----")
    );
    let calls = format!("{:?}", docker.calls().await);
    assert!(!calls.contains("-----BEGIN"));
    certificate.clone()
}

#[tokio::test]
async fn local_start_tunnel_ca_delivers_current_machine_credentials() {
    let docker = FakeDocker::default();
    let ca = TestCa::new();
    let started = execute(
        &docker,
        &[
            "start",
            "--sandbox",
            "demo",
            "--thread",
            "TH-42",
            "--tunnel-ca",
            ca.path(),
        ],
    )
    .await;
    assert_tunnel_delivery(&docker, &started, &ca).await;
}

#[tokio::test]
async fn local_resume_tunnel_ca_delivers_new_incarnation_credentials() {
    let docker = FakeDocker::default();
    let ca = TestCa::new();
    let first = execute(
        &docker,
        &[
            "start",
            "--sandbox",
            "demo",
            "--thread",
            "TH-42",
            "--tunnel-ca",
            ca.path(),
        ],
    )
    .await;
    let first_cert = assert_tunnel_delivery(&docker, &first, &ca).await;
    execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    let resumed = execute(
        &docker,
        &["resume", "--sandbox", "demo", "--tunnel-ca", ca.path()],
    )
    .await;
    assert_ne!(first["machine"]["id"], resumed["machine"]["id"]);
    assert_ne!(
        first_cert,
        assert_tunnel_delivery(&docker, &resumed, &ca).await
    );
}

#[tokio::test]
async fn local_start_and_resume_without_tunnel_ca_deliver_no_runtime_files() {
    let docker = FakeDocker::default();
    let first = execute(
        &docker,
        &["start", "--sandbox", "demo", "--thread", "TH-42"],
    )
    .await;
    assert!(
        tunnel_files(&docker, first["machine"]["id"].as_str().unwrap())
            .await
            .is_empty()
    );
    execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    let resumed = execute(&docker, &["resume", "--sandbox", "demo"]).await;
    assert!(
        tunnel_files(&docker, resumed["machine"]["id"].as_str().unwrap())
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn unreadable_tunnel_ca_fails_clearly_before_launch() {
    let ca = TestCa::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ca.0, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root can bypass permissions. Still exercise a real load failure on root CI runners.
        if wrapt_tunnel_api::TunnelCa::load_dir(&ca.0).is_ok() {
            std::fs::set_permissions(&ca.0, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::remove_file(ca.0.join("ca.key")).unwrap();
        }
    }
    #[cfg(not(unix))]
    std::fs::remove_file(ca.0.join("ca.key")).unwrap();
    for operation in ["start", "resume"] {
        let docker = FakeDocker::default();
        let mut out = vec![];
        let mut args = vec![operation, "--sandbox", "demo", "--tunnel-ca", ca.path()];
        if operation == "start" {
            args.extend(["--thread", "TH-42"]);
        }
        let error = run(command(&args), docker.clone(), &mut out)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("could not load tunnel CA") && error.contains(ca.path()),
            "{error}"
        );
        assert!(out.is_empty());
        assert!(
            execute(&docker, &["list"]).await["machines"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn tunnel_ca_requires_a_thread_key_before_claiming_a_machine() {
    let docker = FakeDocker::default();
    let ca = TestCa::new();
    let mut out = vec![];
    let error = run(
        command(&["start", "--sandbox", "demo", "--tunnel-ca", ca.path()]),
        docker.clone(),
        &mut out,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("thread") && error.contains("tunnel"),
        "{error}"
    );
    assert!(
        execute(&docker, &["list"]).await["machines"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn failed_tunnel_delivery_releases_capacity_and_keeps_workspace() {
    use wrapt_sandbox::{local::guest::GuestOp, provider::RuntimeOwner};
    let docker = FakeDocker::default();
    docker
        .fail_next_exec(
            GuestOp::PutFile {
                path: "/run/wrapt/tunnel/ca.pem".into(),
                owner: RuntimeOwner::Root,
                mode: 0o600,
            },
            b"fictional tunnel delivery failure".to_vec(),
        )
        .await;
    let ca = TestCa::new();
    let mut out = vec![];
    let error = run(
        command(&[
            "start",
            "--sandbox",
            "demo",
            "--thread",
            "TH-42",
            "--tunnel-ca",
            ca.path(),
        ]),
        docker.clone(),
        &mut out,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("fictional tunnel delivery failure"),
        "{error}"
    );
    assert!(out.is_empty());
    let inventory = execute(&docker, &["list"]).await;
    assert!(inventory["machines"].as_array().unwrap().is_empty());
    assert_eq!(inventory["workspaces"].as_array().unwrap().len(), 1);
}

#[test]
fn tunnel_plane_reuses_generic_plane_alias_contract() {
    let plane = parse_plane("workplace-mirror,workplace-tunnel").unwrap();
    assert_eq!(plane[1].role, PlaneRole::Other);
    assert_eq!(plane[1].aliases, ["tunnel"]);
}

#[tokio::test]
async fn tunnel_plane_attaches_on_start_and_resume_with_the_domain_alias() {
    use wrapt_sandbox::testing::fake_docker::DockerCall;
    let docker = FakeDocker::default();
    let mut spec = docker.container_spec("workplace-mirror").await.unwrap();
    spec.name = "workplace-tunnel".into();
    spec.image = "sha256:stable-v1".into();
    docker.create_container(spec).await.unwrap();
    docker.start_container("workplace-tunnel").await.unwrap();
    let started = execute(
        &docker,
        &[
            "start",
            "--sandbox",
            "demo",
            "--thread",
            "TH-42",
            "--plane",
            "workplace-mirror,workplace-tunnel",
        ],
    )
    .await;
    execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    let resumed = execute(
        &docker,
        &[
            "resume",
            "--sandbox",
            "demo",
            "--plane",
            "workplace-mirror,workplace-tunnel",
        ],
    )
    .await;
    assert_ne!(started["machine"]["id"], resumed["machine"]["id"]);
    let calls = docker.calls().await;
    assert_eq!(
        calls
            .iter()
            .filter(
                |call| matches!(call, DockerCall::ConnectNetwork {container, aliases, ..}
        if container == "workplace-tunnel" && aliases == &["tunnel.sb.wrapt.example"])
            )
            .count(),
        2
    );
}

#[test]
fn plane_names_have_fixed_roles_and_aliases_and_allow_empty() {
    let plane = parse_plane("workplace-mirror").unwrap();
    assert_eq!(plane.len(), 1);
    assert_eq!(plane[0].role, PlaneRole::Mirror);
    assert_eq!(plane[0].aliases, ["mirror"]);
    assert_eq!(command(&["list"]).plane.0, plane);
    assert!(parse_plane("").unwrap().is_empty());
    assert!(parse_plane("workplace-mirror,unknown").is_err());
    assert!(parse_plane("workplace-mirror,").is_err());
    assert!(parse_plane("workplace-mirror,workplace-mirror").is_err());
    assert!(command(&["list", "--plane", ""]).plane.0.is_empty());
}

/// ADR-0124: an existing threads host runs its plane under the pre-rename container names, and
/// the command line that starts its control plane must keep working after the rename.
#[test]
fn an_existing_threads_host_plane_list_still_parses() {
    let plane = parse_plane("workplace-mirror,workplace-tunnel").unwrap();
    let names: Vec<&str> = plane.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["workplace-mirror", "workplace-tunnel"]);
    assert_eq!(plane[0].role, PlaneRole::Mirror);
    assert_eq!(plane[1].aliases, ["tunnel"]);
    assert_eq!(command(&["list"]).plane.0[0].name, "workplace-mirror");
}

#[test]
fn egress_plane_environment_is_refused_with_the_owner_decision() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"))
        .env_clear()
        .env("WORKPLACE_SANDBOX_PLANE", "workplace-mirror,wrapt-egress")
        .args([
            "--docker-host",
            "unix:///tmp/fictional.sock",
            "local",
            "list",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("egress tier is not in the thread path"),
        "{message}"
    );
    assert!(
        message.contains("not in the thread path any more"),
        "{message}"
    );
}

#[test]
fn core_url_defaults_and_flag_reach_the_local_config() {
    assert_eq!(
        serde_json::to_value(command(&["list"]).local_config()).unwrap()["core_url"],
        "http://host.lima.internal:8081"
    );
    for url in ["https://core.wrapt.example:8443/", "http://[::1]:8081"] {
        let config = command(&["list", "--core-url", url]).local_config();
        assert_eq!(serde_json::to_value(config).unwrap()["core_url"], url);
    }
}

#[test]
fn invalid_core_urls_are_refused_before_connecting() {
    for url in [
        "",
        "core.wrapt.example",
        "ftp://core.wrapt.example",
        "http://",
        "http:///mcp",
        "http://user@core.wrapt.example",
        "https://user:secret@core.wrapt.example",
        "https://core.wrapt.example?query=1",
        "https://core.wrapt.example#fragment",
        "http://core.wrapt.example:invalid",
        "http://core.wrapt.example:65536",
        "http://[not-ipv6]",
        "http://core wrapt.example",
        "http://core.wrapt.example\\other",
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"))
            .env_clear()
            .args([
                "--docker-host",
                "unix:///tmp/fictional.sock",
                "--core-url",
                url,
                "local",
                "list",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(
            message.contains("http(s) URL without user info, query or fragment"),
            "{url}: {message}"
        );
    }
}

#[test]
fn parses_explicit_environment() {
    if std::env::var_os("WORKPLACE_G3_PARSE_ENV_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact_name("parses_explicit_environment")])
            .env_clear()
            .env("WORKPLACE_G3_PARSE_ENV_CHILD", "1")
            .env("WORKPLACE_SANDBOX_DOCKER_HOST", "unix:///tmp/explicit.sock")
            .env("WORKPLACE_SANDBOX_IMAGE_REPOSITORY", "fictional-thread")
            .env("WORKPLACE_SANDBOX_DOMAIN", "sandbox.wrapt.example")
            .env(
                "WORKPLACE_SANDBOX_CORE_URL",
                "https://core.wrapt.example:8443",
            )
            .env("WORKPLACE_SANDBOX_PLANE", "workplace-mirror")
            .env("WORKPLACE_SANDBOX_MAX_RUNNING", "2")
            .env("WORKPLACE_SANDBOX_THREAD_MEMORY_CAP_MIB", "4096")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert_ran_one_test(
            &String::from_utf8_lossy(&result.stdout),
            "parses_explicit_environment",
        );
        return;
    }
    let cmd = Command::try_parse_from(["wrapt-sandbox", "local", "list"]).unwrap();
    assert_eq!(
        cmd.docker_host.as_deref(),
        Some("unix:///tmp/explicit.sock")
    );
    assert_eq!(cmd.image_repository, "fictional-thread");
    assert_eq!(cmd.domain, "sandbox.wrapt.example");
    assert_eq!(cmd.max_running, Some(2));
    assert_eq!(cmd.thread_memory_cap_mib, Some(4096));
    assert_eq!(cmd.plane.0, parse_plane("workplace-mirror").unwrap());
    assert_eq!(
        serde_json::to_value(cmd.local_config()).unwrap()["core_url"],
        "https://core.wrapt.example:8443"
    );
    let override_cmd = Command::try_parse_from([
        "wrapt-sandbox",
        "local",
        "list",
        "--max-running",
        "5",
        "--plane",
        "",
        "--core-url",
        "http://other-core.wrapt.example:8081",
    ])
    .unwrap();
    assert_eq!(override_cmd.max_running, Some(5));
    assert!(override_cmd.plane.0.is_empty());
    assert_eq!(
        serde_json::to_value(override_cmd.local_config()).unwrap()["core_url"],
        "http://other-core.wrapt.example:8081"
    );
}

#[test]
fn missing_docker_host_explains_how_to_get_the_socket() {
    let error = Command::try_parse_from(["wrapt-sandbox", "local", "list", "--docker-host", ""])
        .unwrap_err();
    assert!(error.to_string().contains("dev/threads-vm.sh docker-host"));

    // Check an actually absent host in an isolated child environment too.
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"))
        .env_remove("WORKPLACE_SANDBOX_DOCKER_HOST")
        .args(["local", "list"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("dev/threads-vm.sh docker-host"));
}

#[test]
fn binary_help_and_unsupported_transports_do_not_connect() {
    let binary = env!("CARGO_BIN_EXE_wrapt-sandbox");
    let help = std::process::Command::new(binary)
        .args(["local", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(help.stderr.is_empty());
    assert!(String::from_utf8_lossy(&help.stdout).contains("doctor"));
    let unsupported = std::process::Command::new(binary)
        .args(["--docker-host", "tcp://127.0.0.1:1", "local", "doctor"])
        .output()
        .unwrap();
    assert!(!unsupported.status.success());
    assert!(unsupported.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&unsupported.stderr)
            .contains("only the threads VM's forwarded socket is supported")
    );
    let unconfirmed = std::process::Command::new(binary)
        .args([
            "--docker-host",
            "unix:///tmp/does-not-exist-wrapt-g3.sock",
            "local",
            "destroy",
            "--sandbox",
            "demo",
        ])
        .output()
        .unwrap();
    assert!(!unconfirmed.status.success());
    assert!(unconfirmed.stdout.is_empty());
    assert!(String::from_utf8_lossy(&unconfirmed.stderr).contains("--yes"));
}

#[tokio::test]
async fn failed_attach_releases_capacity_and_keeps_workspace_for_resume() {
    use wrapt_sandbox::testing::fake_docker::BootBehavior;
    let docker = FakeDocker::default();
    docker
        .set_boot(BootBehavior::Degraded(vec!["fictional.service".into()]))
        .await;
    let mut out = vec![];
    assert!(
        run(
            command(&["start", "--sandbox", "demo"]),
            docker.clone(),
            &mut out
        )
        .await
        .is_err()
    );
    assert!(out.is_empty());
    let inventory = execute(&docker, &["list"]).await;
    assert_eq!(inventory["machines"], json!([]));
    assert_eq!(inventory["workspaces"].as_array().unwrap().len(), 1);
    docker.set_boot(BootBehavior::Running).await;
    let resumed = execute(&docker, &["resume", "--sandbox", "demo"]).await;
    assert_eq!(resumed["workspace"]["id"], inventory["workspaces"][0]["id"]);
}

#[tokio::test]
async fn suspend_terminates_every_claim_for_the_sandbox() {
    use wrapt_sandbox::provider::ClaimRequest;
    let docker = FakeDocker::default();
    let started = execute(&docker, &["start", "--sandbox", "demo"]).await;
    let provider = LocalProvider::connect(LocalConfig::default(), docker.clone())
        .await
        .unwrap();
    let orphan = provider
        .claim(&ClaimRequest {
            token: "demo-orphan".parse().unwrap(),
            sandbox: "demo".parse().unwrap(),
            launch: serde_json::from_value(started["machine"]["launch"].clone()).unwrap(),
            zone: None,
        })
        .await
        .unwrap();
    let suspended = execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    assert_eq!(suspended["detached"], json!([started["machine"]["id"]]));
    assert_eq!(suspended["terminated"].as_array().unwrap().len(), 2);
    assert!(
        suspended["terminated"]
            .as_array()
            .unwrap()
            .contains(&json!(orphan.id))
    );
    let inventory = execute(&docker, &["list"]).await;
    assert_eq!(inventory["machines"], json!([]));
    assert_eq!(inventory["workspaces"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn start_suspend_resume_list_destroy_json() {
    let docker = FakeDocker::default();
    let first = execute(
        &docker,
        &["start", "--sandbox", "demo", "--thread", "TH-42"],
    )
    .await;
    assert_eq!(
        first.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["machine", "workspace"]
    );
    assert_eq!(first["machine"]["sandbox"], "demo");
    assert_eq!(
        first["machine"]["launch"],
        json!({"size":"4x16","channel":"stable","thread":"TH-42"})
    );
    let ws = first["workspace"]["id"].clone();
    let suspended = execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    assert_eq!(
        suspended,
        json!({"sandbox":"demo","detached":[first["machine"]["id"]],"terminated":[first["machine"]["id"]]})
    );
    let resumed = execute(&docker, &["resume", "--sandbox", "demo"]).await;
    assert_eq!(resumed["workspace"]["id"], ws);
    assert_ne!(resumed["machine"]["id"], first["machine"]["id"]);
    let listed = execute(&docker, &["list"]).await;
    assert_eq!(listed["machines"].as_array().unwrap().len(), 1);
    assert_eq!(listed["machines"][0]["attached_workspace"], ws);
    assert_eq!(listed["workspaces"][0]["id"], ws);
    assert_eq!(listed["snapshots"], json!([]));
    let destroyed = execute(&docker, &["destroy", "--sandbox", "demo", "--yes"]).await;
    assert_eq!(
        destroyed,
        json!({"sandbox":"demo","terminated":[resumed["machine"]["id"]],"deleted_snapshots":[],"deleted_workspaces":[ws]})
    );
    assert_eq!(
        execute(&docker, &["list"]).await,
        json!({"machines":[],"workspaces":[],"snapshots":[]})
    );
}

#[tokio::test]
async fn start_twice_refuses_and_destroy_requires_yes() {
    let docker = FakeDocker::default();
    execute(&docker, &["start", "--sandbox", "demo"]).await;
    for args in [
        &["start", "--sandbox", "demo"][..],
        &["destroy", "--sandbox", "demo"][..],
    ] {
        let mut out = Vec::new();
        let error = run(command(args), docker.clone(), &mut out)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(if args[0] == "start" {
            "use resume"
        } else {
            "--yes"
        }));
        assert!(out.is_empty());
    }
    execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    let mut out = Vec::new();
    assert!(
        run(
            command(&["start", "--sandbox", "demo"]),
            docker.clone(),
            &mut out
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("use resume")
    );
}

#[tokio::test]
async fn resume_keeps_nondefault_launch_and_resolves_current_canary() {
    let docker = FakeDocker::default();
    let first = execute(
        &docker,
        &[
            "start",
            "--sandbox",
            "demo",
            "--size",
            "8x32",
            "--channel",
            "canary",
            "--thread",
            "TH-7",
        ],
    )
    .await;
    execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    docker
        .publish_image("wrapt-thread:canary", "sha256:canary-new")
        .await;
    let resumed = execute(&docker, &["resume", "--sandbox", "demo"]).await;
    assert_eq!(resumed["machine"]["launch"], first["machine"]["launch"]);
    assert_eq!(resumed["machine"]["image"]["id"], "sha256:canary-new");
    assert_eq!(resumed["workspace"], first["workspace"]);
}

#[tokio::test]
async fn destroy_deletes_snapshots_and_only_the_selected_sandbox() {
    let docker = FakeDocker::default();
    let started = execute(&docker, &["start", "--sandbox", "demo"]).await;
    execute(&docker, &["suspend", "--sandbox", "demo"]).await;
    let provider = LocalProvider::connect(LocalConfig::default(), docker.clone())
        .await
        .unwrap();
    let ws = serde_json::from_value(started["workspace"]["id"].clone()).unwrap();
    let snapshot = provider
        .snapshot(&ws, &"demo-snap".parse::<ClientToken>().unwrap())
        .await
        .unwrap();
    execute(&docker, &["start", "--sandbox", "other"]).await;
    let destroyed = execute(&docker, &["destroy", "--sandbox", "demo", "--yes"]).await;
    assert_eq!(destroyed["deleted_snapshots"], json!([snapshot]));
    let inventory = execute(&docker, &["list"]).await;
    assert_eq!(inventory["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(inventory["workspaces"][0]["sandbox"], "other");
}

#[tokio::test]
async fn resume_requires_a_workspace() {
    let mut out = Vec::new();
    assert!(
        run(
            command(&["resume", "--sandbox", "missing"]),
            FakeDocker::default(),
            &mut out
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("workspace")
    );
    assert!(out.is_empty());
}

#[tokio::test]
async fn doctor_reports_planes_images_capabilities_and_missing_resources() {
    let docker = FakeDocker::default();
    let report = execute(&docker, &["doctor"]).await;
    assert_eq!(report["server_version"], "29.8.2");
    assert_eq!(report["cpus"], 4);
    assert_eq!(report["memory_bytes"], 8_u64 * 1024 * 1024 * 1024);
    assert_eq!(report["capabilities"]["provider"], "local");
    assert_eq!(
        report["plane"],
        json!([{"name":"workplace-mirror","present":true,"running":true}])
    );
    assert_eq!(report["images"][0]["reference"], "wrapt-thread:stable");
    assert_eq!(report["images"][0]["present"], true);
    docker.remove_image("wrapt-thread:canary").await;
    docker
        .remove_container("workplace-mirror", true)
        .await
        .unwrap();
    let mut out = Vec::new();
    assert!(run(command(&["doctor"]), docker, &mut out).await.is_err());
    let report: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(report["plane"][0]["present"], false);
    assert_eq!(report["images"][1]["present"], false);
    assert_eq!(report["images"][1]["id"], Value::Null);
}

#[tokio::test]
async fn doctor_refuses_docker_desktop() {
    let docker = FakeDocker::default();
    let mut info = docker.info().await.unwrap();
    info.operating_system = "Docker Desktop".into();
    docker.set_info(info).await;
    let mut out = Vec::new();
    let error = run(command(&["doctor"]), docker, &mut out)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        wrapt_sandbox::cli::CliError::Sandbox(SandboxError::NotThreadsVm(_))
    ));
    assert!(out.is_empty());
}

#[tokio::test]
async fn maximum_sandbox_length_still_produces_valid_tokens() {
    let docker = FakeDocker::default();
    let sandbox = "a".repeat(63);
    execute(&docker, &["start", "--sandbox", &sandbox]).await;
    for network in docker.list_networks(&Default::default()).await.unwrap() {
        let token = network.labels.get("harness.token").unwrap();
        assert!(token.len() <= 64 && token.starts_with('a'));
        assert!(
            token
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        );
        token.parse::<ClientToken>().unwrap();
    }
    for volume in docker.list_volumes(&Default::default()).await.unwrap() {
        let token = volume.labels.get("harness.token").unwrap();
        assert!(token.len() <= 64 && token.ends_with("-ws"));
        token.parse::<ClientToken>().unwrap();
    }
}

async fn workspace_id_for(sandbox: &str) -> String {
    let docker = FakeDocker::default();
    execute(&docker, &["start", "--sandbox", sandbox]).await["workspace"]["id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn long_sandbox_tokens_are_distinct_stable_and_keep_short_ids_unchanged() {
    assert_eq!(workspace_id_for("demo").await, "harness-ws-demo-ws");
    let prefix = "a".repeat(61);
    let first_id = format!("{prefix}b");
    let second_id = format!("{prefix}c");
    let first = workspace_id_for(&first_id).await;
    assert_eq!(first, workspace_id_for(&first_id).await);
    assert_ne!(first, workspace_id_for(&second_id).await);
}

#[test]
fn old_harness_environment_names_still_work() {
    if std::env::var_os("WORKPLACE_G3_LEGACY_ENV_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &exact_name("old_harness_environment_names_still_work"),
            ])
            .env_clear()
            .env("WORKPLACE_G3_LEGACY_ENV_CHILD", "1")
            .env("HARNESS_SANDBOX_DOCKER_HOST", "unix:///tmp/old.sock")
            .env("HARNESS_SANDBOX_DOMAIN", "old.wrapt.example")
            .env("HARNESS_SANDBOX_MAX_RUNNING", "3")
            // The new name wins when both are set.
            .env("HARNESS_SANDBOX_IMAGE_REPOSITORY", "old-thread")
            .env("WORKPLACE_SANDBOX_IMAGE_REPOSITORY", "new-thread")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert_ran_one_test(
            &String::from_utf8_lossy(&result.stdout),
            "old_harness_environment_names_still_work",
        );
        return;
    }
    let cmd = Command::try_parse_from(["wrapt-sandbox", "local", "list"]).unwrap();
    assert_eq!(cmd.docker_host.as_deref(), Some("unix:///tmp/old.sock"));
    assert_eq!(cmd.domain, "old.wrapt.example");
    assert_eq!(cmd.max_running, Some(3));
    assert_eq!(cmd.image_repository, "new-thread");
}

#[test]
fn control_accepts_the_server_config_flag_for_the_host_runner() {
    use wrapt_sandbox::cli::{Scope, host_server_config_path};
    let parsed = Command::try_parse_from([
        "wrapt-sandbox",
        "--docker-host",
        "unix:///tmp/test.sock",
        "control",
        "--runner",
        "laptop",
        "--server-config",
        "/etc/wrapt/selfhost.toml",
    ])
    .unwrap();
    let Scope::Control(options) = parsed.command else {
        panic!("expected control");
    };
    assert_eq!(
        options.server_config.as_deref(),
        Some(std::path::Path::new("/etc/wrapt/selfhost.toml"))
    );
    // An explicit file wins over the default lookup.
    assert_eq!(
        host_server_config_path(options.server_config.as_deref()),
        std::path::PathBuf::from("/etc/wrapt/selfhost.toml")
    );
    // Without one the lookup names selfhost.toml or default.toml of the configuration directory.
    let default = host_server_config_path(None);
    assert!(
        matches!(
            default.file_name().and_then(|n| n.to_str()),
            Some("selfhost.toml" | "default.toml")
        ),
        "{default:?}"
    );
}

#[test]
fn clap_arguments_follow_the_newest_set_spelling() {
    if std::env::var_os("WORKPLACE_G3_WRAPT_ENV_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &exact_name("clap_arguments_follow_the_newest_set_spelling"),
                "--nocapture",
            ])
            .env_clear()
            .env("WORKPLACE_G3_WRAPT_ENV_CHILD", "1")
            .env("HARNESS_SANDBOX_DOMAIN", "harness.wrapt.example")
            .env("WORKPLACE_SANDBOX_DOMAIN", "wrapt.wrapt.example")
            .env("WRAPT_SANDBOX_DOMAIN", "wrapt.wrapt.example")
            .env("WORKPLACE_SANDBOX_MAX_RUNNING", "4")
            .env("HARNESS_SANDBOX_MAX_RUNNING", "3")
            .env("HARNESS_SANDBOX_DOCKER_HOST", "unix:///tmp/old.sock")
            .env("WRAPT_SANDBOX_IMAGE_REPOSITORY", "wrapt-thread")
            .env("HARNESS_SANDBOX_IMAGE_REPOSITORY", "old-thread")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_ran_one_test(
            &String::from_utf8_lossy(&result.stdout),
            "clap_arguments_follow_the_newest_set_spelling",
        );
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(
            !stderr.contains("WRAPT_SANDBOX_DOMAIN is deprecated"),
            "{stderr}"
        );
        assert_eq!(
            stderr.contains("WORKPLACE_SANDBOX_MAX_RUNNING is deprecated"),
            wrapt_core::legacy_env::WARN_WORKPLACE,
            "Wrapt names are read silently until WR2: {stderr}"
        );
        assert!(
            !stderr.contains("HARNESS_SANDBOX_DOMAIN is deprecated"),
            "{stderr}"
        );
        assert!(
            stderr.contains("HARNESS_SANDBOX_DOCKER_HOST is deprecated, use "),
            "{stderr}"
        );
        return;
    }
    let cmd = Command::try_parse_from(["wrapt-sandbox", "local", "list"]).unwrap();
    assert_eq!(cmd.domain, "wrapt.wrapt.example");
    assert_eq!(cmd.max_running, Some(4));
    assert_eq!(cmd.docker_host.as_deref(), Some("unix:///tmp/old.sock"));
    assert_eq!(cmd.image_repository, "wrapt-thread");
}

#[test]
fn the_configuration_and_data_directories_follow_the_newest_spelling() {
    use std::ffi::OsString;
    use wrapt_sandbox::cli::{data_dir_from, host_server_config_path_from};
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old");
    let new = dir.path().join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(new.join("selfhost.toml"), "").unwrap();
    let new_s = new.to_str().unwrap().to_owned();
    let old_s = old.to_str().unwrap().to_owned();
    let get = move |n: &str| match n {
        "WRAPT_CONFIG_DIR" => Some(OsString::from(&new_s)),
        "HARNESS_CONFIG_DIR" => Some(OsString::from(&old_s)),
        "WRAPT_DATA_DIR" => Some(OsString::from("/srv/new-data")),
        "WORKPLACE_DATA_DIR" => Some(OsString::from("/srv/data")),
        _ => None,
    };
    assert_eq!(
        host_server_config_path_from(None, &get),
        new.join("selfhost.toml")
    );
    assert_eq!(
        data_dir_from(&get),
        Some(std::path::PathBuf::from("/srv/new-data"))
    );
    let only_old = |n: &str| (n == "HARNESS_DATA_DIR").then(|| OsString::from("/srv/old-data"));
    assert_eq!(
        data_dir_from(only_old),
        Some(std::path::PathBuf::from("/srv/old-data"))
    );
}
