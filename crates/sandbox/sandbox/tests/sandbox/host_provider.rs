//! The host provider (OS4d plan Task 4, amendments B1, B2, M1, M3, M4): capabilities, claim
//! refusal paths, the command-context hook, attach with real worktrees and a fake threadd, runtime
//! files on the memory volume, detach and terminate, inventory, the fence and the relay.
//!
//! Real behaviour runs over temp dirs, a fake `wrapt-threadd` shell script and local `file://`
//! repositories: no agent, no model, no network, no OS user is created. The privilege drop of
//! `agent_user` is only exercised as recorded commands.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]
use crate::fake_core;
use crate::fixtures;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use secrecy::SecretString;
use wrapt_sandbox::fence::EpochCell;
use wrapt_sandbox::host::asuser::{AsUser, DirectUser, Invocation, RecordingUser};
use wrapt_sandbox::host::config::HostConfig;
use wrapt_sandbox::host::identity::{AgentIdentity, IdentityLookup};
use wrapt_sandbox::host::policy::{BindingKind, FsTypeProbe, ProtectedPaths, SocketProbe};
use wrapt_sandbox::host::process::{ProcEntry, ProcScan, PsScan, SandboxTag};
use wrapt_sandbox::host::volume::DirVolume;
use wrapt_sandbox::host::{
    HostContext, HostDeps, HostProvider, HostSettings, REFUSED_PREFIX, Resources,
};
use wrapt_sandbox::provider::*;
use wrapt_sandbox::runner::CommandContext;
use wrapt_sandbox::{GuestLink, control::core_client::CoreClient, control::worker::Worker};
use wrapt_threads_api::internal::RepoSpec;

struct Tmpfs;
impl FsTypeProbe for Tmpfs {
    fn fs_type(&self, _: &Path) -> Option<String> {
        Some("tmpfs".into())
    }
}

#[derive(Default)]
struct OpenSockets(Vec<PathBuf>);
impl SocketProbe for OpenSockets {
    fn accessible(&self, s: &Path) -> bool {
        self.0.iter().any(|p| p == s)
    }
}

fn enabled() -> HostConfig {
    HostConfig {
        enabled: true,
        acknowledge_server_user: true,
        ..HostConfig::default()
    }
}

/// A fake `wrapt-threadd`: records its argv and environment in its run directory, creates
/// the socket file, and stays alive. `relay` echoes stdin.
fn write_fake_threadd(path: &Path) {
    std::fs::write(
        path,
        "#!/bin/sh\nif [ \"$1\" = relay ]; then exec cat; fi\nALL=$(printf '%s\\n' \"$@\")\nwhile [ $# -gt 0 ]; do case \"$1\" in --run-dir) RUN=$2; shift;; esac; shift; done\nmkdir -p \"$RUN\"; printf '%s\\n' \"$ALL\" > \"$RUN/argv.txt\"; env > \"$RUN/env.txt\"; : > \"$RUN/threadd.sock\"\nexec /bin/sleep 7777\n",
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fx {
    tmp: tempfile::TempDir,
    provider: HostProvider,
}

impl Drop for Fx {
    fn drop(&mut self) {
        // Leave no daemon behind, whatever a failed test left running.
        if let Ok(rd) = std::fs::read_dir(self.tmp.path().join("root/state/pids")) {
            for e in rd.filter_map(Result::ok) {
                if let Some(pid) = std::fs::read_to_string(e.path())
                    .ok()
                    .and_then(|t| t.split('\t').next()?.trim().parse::<u32>().ok())
                {
                    let _ = std::process::Command::new("kill")
                        .args(["-9", "--", &format!("-{pid}")])
                        .output();
                }
            }
        }
    }
}

fn base_settings(tmp: &Path, config: HostConfig) -> HostSettings {
    let mut s = HostSettings::from_environment(config, ProtectedPaths::default());
    s.root = tmp.join("root");
    s.toolchain_dir = None;
    s.driver_command = Some("true".into());
    s.threadd_binary = tmp.join("fake-threadd");
    // The fake creates its socket file last, after it recorded its arguments.
    s.wait_for_socket = true;
    s.sockets = Vec::new();
    s.max_running = 3;
    s.resources = Resources {
        cpus: 4,
        memory_mib: 16384,
    };
    s.path_env = std::env::var("PATH").unwrap();
    s.agent_home = tmp.to_path_buf();
    s.login_accounts = None;
    s.systemd = false;
    s.ready_timeout = std::time::Duration::from_secs(5);
    s.stop_grace = std::time::Duration::from_millis(500);
    s.repo_url_template = format!("file://{}/remotes/{{repo}}.git", tmp.display());
    s
}

fn deps(
    tmp: &Path,
    exec: Arc<dyn AsUser>,
    scan: Arc<dyn ProcScan>,
    sockets: OpenSockets,
) -> HostDeps {
    std::fs::create_dir_all(tmp.join("mem")).unwrap();
    HostDeps {
        exec,
        scan,
        volume: Arc::new(DirVolume::new(
            Arc::new(DirectUser),
            vec![tmp.join("mem")],
            Arc::new(Tmpfs),
            &tmp.join("volumes"),
        )),
        sockets: Arc::new(sockets),
    }
}

fn fixture_with(
    config: HostConfig,
    tweak: impl FnOnce(&mut HostSettings),
    sockets: OpenSockets,
) -> Fx {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    write_fake_threadd(&tmp.path().join("fake-threadd"));
    let mut s = base_settings(tmp.path(), config);
    tweak(&mut s);
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    let d = deps(
        tmp.path(),
        exec.clone(),
        Arc::new(PsScan::new(exec)),
        sockets,
    );
    let provider = HostProvider::with_deps(s, d);
    Fx { tmp, provider }
}

fn fixture() -> Fx {
    let fx = fixture_with(enabled(), |_| {}, OpenSockets::default());
    assert_ne!(
        wrapt_sandbox::host::current_uid(),
        0,
        "run the tests as an ordinary user"
    );
    fx
}

fn ctx(generation: u64, members: Option<u32>) -> HostContext {
    HostContext {
        generation,
        thread: "TH-12".into(),
        owner_handle: "ana".into(),
        kind: BindingKind::Interactive,
        instance_members: members,
        repos: Vec::new(),
    }
}

fn launch() -> LaunchSettings {
    LaunchSettings {
        size: "4x16".parse().unwrap(),
        channel: ImageChannel::Stable,
        thread: Some("TH-12".parse().unwrap()),
    }
}

fn claim_req(token: &str, sandbox: &str) -> ClaimRequest {
    ClaimRequest {
        token: token.parse().unwrap(),
        sandbox: sandbox.parse().unwrap(),
        launch: launch(),
        zone: None,
    }
}

fn ws_req(token: &str, sandbox: &str) -> WorkspaceRequest {
    WorkspaceRequest {
        token: token.parse().unwrap(),
        sandbox: sandbox.parse().unwrap(),
        size_gb: 60,
        zone: "host".parse().unwrap(),
        launch: launch(),
        from: None,
    }
}

/// Claim, create the workspace and attach on a sandbox the policy allows.
async fn up(fx: &Fx, sandbox: &str) -> (Machine, Workspace, Machine) {
    fx.provider.set_context(sandbox, ctx(1, Some(1)));
    let m = fx
        .provider
        .claim(&claim_req(&format!("{sandbox}-c"), sandbox))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req(&format!("{sandbox}-w"), sandbox))
        .await
        .unwrap();
    let attached = fx.provider.attach(&m, &ws.id).await.unwrap();
    (m, ws, attached)
}

fn code(e: &SandboxError) -> String {
    e.to_string()
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .is_ok_and(|o| o.status.success())
        && std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|o| !String::from_utf8_lossy(&o.stdout).trim().starts_with('Z'))
}

fn pid_of(fx: &Fx, sandbox: &str) -> u32 {
    std::fs::read_to_string(fx.tmp.path().join(format!("root/state/pids/{sandbox}.pid")))
        .unwrap()
        .split('\t')
        .next()
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn wait_gone(pid: u32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while alive(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "process {pid} did not exit"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

// ---- capabilities ----

#[test]
fn capabilities_are_declared_honestly() {
    let fx = fixture();
    let c = fx.provider.capabilities();
    assert_eq!(c.provider, "host");
    assert_eq!(c.isolation, Isolation::Process);
    assert_eq!(c.persistence, Persistence::Directory);
    assert!(!c.snapshots && !c.memory_suspend && !c.workspace_quota);
    assert!(c.runtime_files);
    assert_eq!(c.docker_in_thread, DockerInThread::None);
    assert_eq!(c.egress, EgressKind::Open);
    assert_eq!(c.guest_transport, GuestTransport::Exec);
    assert_eq!(c.secrets, SecretsKind::Memory);
    assert_eq!(c.image, ImageKind::HostToolchain);
    // No tunnel was configured for this control plane: chat only (LC1).
    assert_eq!(c.console, ConsoleKind::None);
    assert_eq!(c.reachability, Reachability::Lan);
    assert_eq!(
        c.max_limits,
        Limits {
            cpus: 4,
            memory_mib: 16384
        }
    );
    assert_eq!(c.max_running, Some(3));
    // The host daemon is declared only when the server file allows it.
    let daemon = fixture_with(
        HostConfig {
            allow_host_daemon: true,
            ..enabled()
        },
        |_| {},
        OpenSockets::default(),
    );
    assert_eq!(
        daemon.provider.capabilities().docker_in_thread,
        DockerInThread::HostDaemon
    );
    assert_eq!(fx.provider.runs_as(), "server-user");
}

/// ADR-0117 principle 4 (LC1): the console is announced only when the control plane has a
/// tunnel (a tunnel source and an address) and `tmux` is on the runner's `PATH`.
#[test]
fn the_console_is_announced_only_with_a_tunnel_and_tmux() {
    let bin = tempfile::tempdir().unwrap();
    let tmux = bin.path().join("tmux");
    std::fs::write(&tmux, "#!/bin/sh\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let with_tmux = format!("{}:/usr/bin:/bin", bin.path().display());
    let empty = tempfile::tempdir().unwrap();
    let without_tmux = empty.path().display().to_string();
    for (tunnel, path, want) in [
        (false, with_tmux.clone(), ConsoleKind::None),
        (true, without_tmux, ConsoleKind::None),
        (true, with_tmux, ConsoleKind::Tunnel),
    ] {
        let fx = fixture_with(
            enabled(),
            |s| {
                s.console_tunnel = tunnel;
                s.path_env = path.clone();
            },
            OpenSockets::default(),
        );
        assert_eq!(fx.provider.capabilities().console, want, "{tunnel} {path}");
    }
}

#[tokio::test]
async fn limits_are_the_size_clipped_to_what_the_host_has() {
    let fx = fixture_with(
        enabled(),
        |s| {
            s.resources = Resources {
                cpus: 2,
                memory_mib: 4096,
            }
        },
        OpenSockets::default(),
    );
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    assert_eq!(
        m.limits,
        Limits {
            cpus: 2,
            memory_mib: 4096
        }
    );
    assert!(m.limits.cpus <= fx.provider.capabilities().max_limits.cpus);
    assert_eq!(m.image.reference, "host-toolchain");
}

// ---- the command context (M1) and the policy at claim ----

#[tokio::test]
async fn an_operation_without_a_command_context_is_refused() {
    let fx = fixture();
    let e = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("no_command_context"), "{e}");
    let e = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("no_command_context"), "{e}");
    assert!(
        !fx.tmp.path().join("root/state/claims").exists(),
        "nothing was recorded"
    );
}

#[tokio::test]
async fn a_command_older_than_one_already_seen_invalidates_the_context() {
    let fx = fixture();
    fx.provider.set_context("th-1", ctx(5, Some(1)));
    fx.provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    fx.provider.set_context("th-1", ctx(3, Some(1)));
    let e = fx
        .provider
        .claim(&claim_req("tok-2", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("no_command_context"), "{e}");
    // A command at or above the highest generation seen works again.
    fx.provider.set_context("th-1", ctx(5, Some(1)));
    fx.provider
        .claim(&claim_req("tok-2", "th-1"))
        .await
        .unwrap();
    // Contexts are per sandbox.
    let e = fx
        .provider
        .claim(&claim_req("tok-3", "th-2"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("no_command_context"));
}

#[tokio::test]
async fn a_command_without_the_member_count_is_refused_so_an_older_core_fails_closed() {
    let fx = fixture();
    // The real hook: a command from today's core carries no instance_members.
    fx.provider.prepare(&fixtures::command());
    let e = fx
        .provider
        .claim(&claim_req("tok-1", "th-12"))
        .await
        .unwrap_err();
    assert!(
        matches!(e, SandboxError::InvalidRequest(_)),
        "a refusal is a typed, non-retryable failure"
    );
    assert!(
        code(&e).contains(&format!("{REFUSED_PREFIX}instance_members_unknown")),
        "{e}"
    );
    assert!(!fx.tmp.path().join("root/state/machines").exists());
}

#[test]
fn the_member_count_comes_from_the_command_field() {
    let mut c = fixtures::command();
    assert_eq!(wrapt_sandbox::host::instance_members_of(&c), None);
    c.instance_members = Some(1);
    assert_eq!(wrapt_sandbox::host::instance_members_of(&c), Some(1));
    // The context the hook records carries it, so the policy sees what the core said.
    let ctx = wrapt_sandbox::host::HostContext::from_command(&c);
    assert_eq!(ctx.instance_members, Some(1));
}

#[tokio::test]
async fn each_policy_refusal_reaches_the_claim_with_its_code() {
    // 1: disabled.
    let off = fixture_with(HostConfig::default(), |_| {}, OpenSockets::default());
    off.provider.set_context("th-1", ctx(1, Some(1)));
    assert!(
        code(
            &off.provider
                .claim(&claim_req("t", "th-1"))
                .await
                .unwrap_err()
        )
        .contains("host_not_enabled")
    );
    // 1: a shared server, the owner not listed.
    let fx = fixture();
    fx.provider.set_context("th-1", ctx(1, Some(2)));
    assert!(
        code(
            &fx.provider
                .claim(&claim_req("t", "th-1"))
                .await
                .unwrap_err()
        )
        .contains("shared_server")
    );
    // ... and listed.
    let listed = fixture_with(
        HostConfig {
            allowed_users: vec!["ana".into()],
            ..enabled()
        },
        |_| {},
        OpenSockets::default(),
    );
    listed.provider.set_context("th-1", ctx(1, Some(2)));
    listed
        .provider
        .claim(&claim_req("t", "th-1"))
        .await
        .unwrap();
    // 2: no agent_user and no acknowledgement.
    let ack = fixture_with(
        HostConfig {
            acknowledge_server_user: false,
            ..enabled()
        },
        |_| {},
        OpenSockets::default(),
    );
    ack.provider.set_context("th-1", ctx(1, Some(1)));
    assert!(
        code(
            &ack.provider
                .claim(&claim_req("t", "th-1"))
                .await
                .unwrap_err()
        )
        .contains("server_user_unacknowledged")
    );
    // 3: a run root that is the server's own configuration directory.
    let secret = fixture_with(
        enabled(),
        |s| {
            s.protected = ProtectedPaths {
                config_dir: Some(s.root.clone()),
                ..ProtectedPaths::default()
            };
        },
        OpenSockets::default(),
    );
    secret.provider.set_context("th-1", ctx(1, Some(1)));
    assert!(
        code(
            &secret
                .provider
                .claim(&claim_req("t", "th-1"))
                .await
                .unwrap_err()
        )
        .contains("path_under_server_secrets")
    );
    // 5: a Loop run without allow_loops.
    let looped = fixture();
    looped.provider.set_context(
        "th-1",
        HostContext {
            kind: BindingKind::Loop,
            ..ctx(1, Some(1))
        },
    );
    assert!(
        code(
            &looped
                .provider
                .claim(&claim_req("t", "th-1"))
                .await
                .unwrap_err()
        )
        .contains("loops_not_allowed")
    );
    // 4 with 1: host-daemon allowed on a shared server is refused.
    let daemon = fixture_with(
        HostConfig {
            allow_host_daemon: true,
            allowed_users: vec!["ana".into()],
            ..enabled()
        },
        |_| {},
        OpenSockets::default(),
    );
    daemon.provider.set_context("th-1", ctx(1, Some(2)));
    assert!(
        code(
            &daemon
                .provider
                .claim(&claim_req("t", "th-1"))
                .await
                .unwrap_err()
        )
        .contains("host_daemon_with_members")
    );
}

#[tokio::test]
async fn a_container_socket_the_agent_can_reach_refuses_the_claim_and_the_executor_asks_as_the_agent()
 {
    // B2: the probe is injectable; a stand-in socket path outside the run directory.
    let socket = PathBuf::from("/tmp/wp-stand-in-docker.sock");
    let fx = fixture_with(
        enabled(),
        |s| s.sockets = vec![socket.clone()],
        OpenSockets(vec![socket.clone()]),
    );
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let e = fx
        .provider
        .claim(&claim_req("t", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("container_socket_accessible"), "{e}");
    // With allow_host_daemon on a single-member instance the same socket is allowed.
    let allowed = fixture_with(
        HostConfig {
            allow_host_daemon: true,
            ..enabled()
        },
        |s| s.sockets = vec![socket.clone()],
        OpenSockets(vec![socket.clone()]),
    );
    allowed.provider.set_context("th-1", ctx(1, Some(1)));
    allowed
        .provider
        .claim(&claim_req("t", "th-1"))
        .await
        .unwrap();
    // The real probe runs `test` through the executor, so the agent's identity is what counts.
    let exec = Arc::new(RecordingUser::with_responder(Some("agent"), |_| {
        wrapt_sandbox::host::asuser::Output {
            status: 0,
            ..Default::default()
        }
    }));
    let probe = wrapt_sandbox::host::ExecSocketProbe::new(exec.clone());
    assert!(probe.accessible(Path::new("/var/run/docker.sock")));
    let call = exec.invocations().pop().unwrap();
    assert_eq!(call.program, "sh");
    assert_eq!(
        call.args.last().map(String::as_str),
        Some("/var/run/docker.sock")
    );
}

#[tokio::test]
async fn an_absent_or_unreadable_server_file_means_disabled_and_fails_closed_at_claim() {
    // The profile builds without the file (see the runner build tests); the claim refuses.
    let tmp = tempfile::tempdir().unwrap();
    let absent = HostConfig::load(&tmp.path().join("missing.toml"));
    assert!(!absent.enabled);
    let fx = fixture_with(absent, |_| {}, OpenSockets::default());
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let e = fx
        .provider
        .claim(&claim_req("t", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("host_not_enabled"), "{e}");
    // The file that enables it makes the same claim work.
    std::fs::write(
        tmp.path().join("selfhost.toml"),
        "[runners.host]\nenabled = true\nacknowledge_server_user = true\n",
    )
    .unwrap();
    let on = fixture_with(
        HostConfig::load(&tmp.path().join("selfhost.toml")),
        |_| {},
        OpenSockets::default(),
    );
    on.provider.set_context("th-1", ctx(1, Some(1)));
    on.provider.claim(&claim_req("t", "th-1")).await.unwrap();
}

// ---- claim, workspace ----

#[tokio::test]
async fn claim_is_idempotent_creates_the_run_directory_privately_and_conflicts_on_changed_arguments()
 {
    let fx = fixture();
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let req = claim_req("tok-1", "th-1");
    let m = fx.provider.claim(&req).await.unwrap();
    assert!(m.address.is_none(), "no address before attach");
    assert_eq!(fx.provider.claim(&req).await.unwrap(), m);
    let run = fx.provider.run_dir("th-1").unwrap();
    assert_eq!(
        std::fs::metadata(&run).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let mut changed = req.clone();
    changed.launch.size = "8x32".parse().unwrap();
    assert!(matches!(
        fx.provider.claim(&changed).await,
        Err(SandboxError::Conflict(_))
    ));
    let mut zone = req.clone();
    zone.zone = Some("other".parse().unwrap());
    assert!(fx.provider.claim(&zone).await.is_err());
}

#[tokio::test]
async fn capacity_counts_claims_and_terminate_frees_it() {
    let fx = fixture();
    let mut machines = Vec::new();
    for i in 0..3 {
        let sb = format!("th-{i}");
        fx.provider.set_context(&sb, ctx(1, Some(1)));
        machines.push(
            fx.provider
                .claim(&claim_req(&format!("tok-{i}"), &sb))
                .await
                .unwrap(),
        );
    }
    fx.provider.set_context("th-9", ctx(1, Some(1)));
    assert!(matches!(
        fx.provider.claim(&claim_req("tok-9", "th-9")).await,
        Err(SandboxError::CapacityExhausted { running: 3, max: 3 })
    ));
    fx.provider.terminate(&machines[0]).await.unwrap();
    fx.provider
        .claim(&claim_req("tok-9", "th-9"))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_workspace_is_a_directory_and_snapshots_are_unsupported() {
    let fx = fixture();
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let req = ws_req("ws-1", "th-1");
    let ws = fx.provider.create_workspace(&req).await.unwrap();
    assert_eq!(fx.provider.create_workspace(&req).await.unwrap(), ws);
    assert!(
        fx.provider
            .run_dir("th-1")
            .unwrap()
            .join("workspace")
            .is_dir()
    );
    let mut other = req.clone();
    other.size_gb = 61;
    assert!(matches!(
        fx.provider.create_workspace(&other).await,
        Err(SandboxError::Conflict(_))
    ));
    let mut from = ws_req("ws-2", "th-1");
    from.from = Some("harness-snap-x".parse().unwrap());
    assert!(matches!(
        fx.provider.create_workspace(&from).await,
        Err(SandboxError::Unsupported(_))
    ));
    assert!(matches!(
        fx.provider
            .snapshot(&ws.id, &"snap-1".parse().unwrap())
            .await,
        Err(SandboxError::Unsupported(_))
    ));
    fx.provider
        .delete_snapshot(&"harness-snap-none".parse().unwrap())
        .await
        .unwrap();
}

// ---- attach, run, detach ----

#[tokio::test]
async fn attach_starts_an_isolated_daemon_with_a_cleared_environment_and_private_directories() {
    let fx = fixture();
    let (m, ws, attached) = up(&fx, "th-1").await;
    assert_eq!(attached.id, m.id);
    assert!(attached.address.is_some_and(|a| a.is_loopback()));
    assert_eq!(
        fx.provider.attach(&m, &ws.id).await.unwrap(),
        attached,
        "the same pair is idempotent"
    );
    let run = fx.provider.run_dir("th-1").unwrap();
    let mem = fx.provider.runtime_dir("th-1").unwrap();
    for dir in [&run, &mem] {
        assert_eq!(
            std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
            0o700,
            "{}",
            dir.display()
        );
    }
    assert!(
        mem.starts_with(fx.tmp.path().join("mem")),
        "the runtime directory is on the memory volume"
    );
    // What the fake threadd saw: flags and environment.
    let argv = std::fs::read_to_string(mem.join("threadd/argv.txt")).unwrap();
    for want in [
        "serve",
        "--repositories-present",
        "--mcp-listen",
        "127.0.0.1:",
        "--tmux-socket",
    ] {
        assert!(argv.contains(want), "{want} missing from {argv}");
    }
    assert!(argv.contains(&mem.join("tunnel").to_string_lossy().into_owned()));
    assert!(argv.contains(&run.join("workspace").to_string_lossy().into_owned()));
    let env = std::fs::read_to_string(mem.join("threadd/env.txt")).unwrap();
    let tag = SandboxTag::new(&fx.tmp.path().join("root"), "th-1");
    assert!(env.contains(&format!("WRAPT_SANDBOX_ID={}\n", tag.value())));
    assert!(!env.contains("WRAPT__"), "{env}");
    assert!(!env.contains("DOCKER_HOST"));
    assert!(
        !env.contains("CARGO"),
        "a cleared environment does not carry the caller's variables"
    );
    // The runtime configuration threadd reads lives on the memory volume too.
    assert!(mem.join("threadd.json").is_file() && mem.join("agent.env").is_file());
    let agent_env = std::fs::read_to_string(mem.join("agent.env")).unwrap();
    assert!(agent_env.contains("WRAPT_MCP_URL=http://127.0.0.1:8081/mcp"));
    assert!(alive(pid_of(&fx, "th-1")));
}

/// ADR-0054 (2026-12-09): every thread of the runner gets one shared directory of Codex logins
/// on memory; stopping one thread leaves it for the others.
#[tokio::test]
async fn every_thread_gets_the_one_shared_codex_login_directory_on_memory() {
    let fx = fixture();
    let (a, _, _) = up(&fx, "th-a").await;
    let _ = up(&fx, "th-b").await;
    let shared: Vec<PathBuf> = ["th-a", "th-b"]
        .iter()
        .map(|s| {
            let argv = std::fs::read_to_string(
                fx.provider.runtime_dir(s).unwrap().join("threadd/argv.txt"),
            )
            .unwrap();
            let mut lines = argv.lines();
            lines
                .find(|l| *l == "--codex-auth-shared-dir")
                .expect("the flag");
            PathBuf::from(lines.next().expect("its value"))
        })
        .collect();
    assert_eq!(shared[0], shared[1]);
    let dir = &shared[0];
    assert!(
        dir.starts_with(fx.tmp.path().join("mem")),
        "on the memory volume"
    );
    assert_eq!(
        std::fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let ws_a = fx
        .provider
        .inventory()
        .await
        .unwrap()
        .workspaces
        .iter()
        .find(|w| w.sandbox.as_str() == "th-a")
        .unwrap()
        .id
        .clone();
    let pa = pid_of(&fx, "th-a");
    fx.provider.detach(&a, &ws_a).await.unwrap();
    wait_gone(pa);
    assert!(fx.provider.runtime_dir("th-a").is_none());
    assert!(dir.is_dir(), "the other thread still uses it");
}

/// Concurrent starts never mount the shared volume twice.
#[test]
fn the_shared_codex_login_volume_is_mounted_once_under_concurrent_first_use() {
    use std::sync::atomic::AtomicUsize;
    use wrapt_sandbox::host::volume::{RuntimeVolume, VolumeError};
    struct Counting {
        mounts: AtomicUsize,
        base: PathBuf,
    }
    impl RuntimeVolume for Counting {
        fn check(&self) -> Result<(), wrapt_sandbox::host::policy::Refusal> {
            Ok(())
        }
        fn mount(&self, sandbox: &str) -> Result<PathBuf, VolumeError> {
            self.mounts.fetch_add(1, Ordering::SeqCst);
            // A slow attach, as hdiutil and diskutil are.
            std::thread::sleep(std::time::Duration::from_millis(50));
            let dir = self.base.join(sandbox);
            std::fs::create_dir_all(&dir)?;
            Ok(dir)
        }
        fn unmount(&self, _: &str) -> Result<(), VolumeError> {
            Ok(())
        }
        fn existing(&self, sandbox: &str) -> Option<PathBuf> {
            let dir = self.base.join(sandbox);
            dir.is_dir().then_some(dir)
        }
    }
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    let volume = Arc::new(Counting {
        mounts: AtomicUsize::new(0),
        base: tmp.path().join("mem"),
    });
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    let d = HostDeps {
        exec: exec.clone(),
        scan: Arc::new(PsScan::new(exec)),
        volume: volume.clone(),
        sockets: Arc::new(OpenSockets::default()),
    };
    let p = HostProvider::with_deps(base_settings(tmp.path(), enabled()), d);
    let barrier = Arc::new(std::sync::Barrier::new(8));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (p, barrier) = (p.clone(), barrier.clone());
            std::thread::spawn(move || {
                barrier.wait();
                p.codex_logins_dir().unwrap()
            })
        })
        .collect();
    let paths: Vec<PathBuf> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(volume.mounts.load(Ordering::SeqCst), 1);
    assert!(paths.iter().all(|p| *p == paths[0]));
    assert_eq!(paths[0], tmp.path().join("mem/codex.logins"));
}

/// The cached Codex login directory is used only while the volume still says it is its own: a
/// directory at the same path that the volume no longer vouches for (detached, and something
/// else there now) is never handed to threadd for login files (2026-12-19).
#[test]
fn the_cached_codex_login_directory_is_used_only_while_the_volume_vouches_for_it() {
    use std::sync::atomic::AtomicUsize;
    use wrapt_sandbox::host::volume::{RuntimeVolume, VolumeError};
    struct Losable {
        mounts: AtomicUsize,
        lost: AtomicBool,
        base: PathBuf,
    }
    impl RuntimeVolume for Losable {
        fn check(&self) -> Result<(), wrapt_sandbox::host::policy::Refusal> {
            Ok(())
        }
        fn mount(&self, sandbox: &str) -> Result<PathBuf, VolumeError> {
            let n = self.mounts.fetch_add(1, Ordering::SeqCst);
            self.lost.store(false, Ordering::SeqCst);
            let dir = self.base.join(format!("{sandbox}-{n}"));
            std::fs::create_dir_all(&dir)?;
            Ok(dir)
        }
        fn unmount(&self, _: &str) -> Result<(), VolumeError> {
            Ok(())
        }
        fn existing(&self, sandbox: &str) -> Option<PathBuf> {
            if self.lost.load(Ordering::SeqCst) {
                return None;
            }
            let n = self.mounts.load(Ordering::SeqCst).checked_sub(1)?;
            Some(self.base.join(format!("{sandbox}-{n}")))
        }
    }
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    let volume = Arc::new(Losable {
        mounts: AtomicUsize::new(0),
        lost: AtomicBool::new(false),
        base: tmp.path().join("mem"),
    });
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    let d = HostDeps {
        exec: exec.clone(),
        scan: Arc::new(PsScan::new(exec)),
        volume: volume.clone(),
        sockets: Arc::new(OpenSockets::default()),
    };
    let p = HostProvider::with_deps(base_settings(tmp.path(), enabled()), d);
    let first = p.codex_logins_dir().unwrap();
    assert_eq!(
        p.codex_logins_dir().unwrap(),
        first,
        "cached while vouched for"
    );
    assert_eq!(volume.mounts.load(Ordering::SeqCst), 1);
    // The volume is gone; the directory at the cached path still exists (someone else's now).
    volume.lost.store(true, Ordering::SeqCst);
    assert!(first.is_dir());
    let second = p.codex_logins_dir().unwrap();
    assert_eq!(volume.mounts.load(Ordering::SeqCst), 2, "mounted afresh");
    assert_ne!(second, first);
}

/// A memory volume of plain directories; the tests say whether the login volume is an old one
/// that others can read (`old`) and whether a program uses it (`busy`).
struct TestVolume {
    base: PathBuf,
    made: std::sync::Mutex<Vec<(String, PathBuf)>>,
    old: AtomicBool,
    busy: AtomicBool,
}

/// Where a [`TestVolume`] puts an ejected volume.
fn gone(dir: &Path) -> PathBuf {
    PathBuf::from(format!("{}.gone", dir.display()))
}

impl TestVolume {
    fn exposed(&self, name: &str) -> bool {
        name == wrapt_sandbox::host::CODEX_LOGINS && self.old.load(Ordering::SeqCst)
    }
}

impl wrapt_sandbox::host::volume::RuntimeVolume for TestVolume {
    fn check(&self) -> Result<(), wrapt_sandbox::host::policy::Refusal> {
        Ok(())
    }
    fn mount(&self, name: &str) -> Result<PathBuf, wrapt_sandbox::host::volume::VolumeError> {
        if let Some(dir) = self.existing(name).filter(|_| !self.exposed(name)) {
            return Ok(dir);
        }
        let mut made = self.made.lock().unwrap();
        let dir = self.base.join(format!("{name}-{}", made.len()));
        std::fs::create_dir_all(&dir)?;
        made.push((name.to_owned(), dir.clone()));
        if name == wrapt_sandbox::host::CODEX_LOGINS {
            self.old.store(false, Ordering::SeqCst);
        }
        Ok(dir)
    }
    fn unmount(&self, name: &str) -> Result<(), wrapt_sandbox::host::volume::VolumeError> {
        if let Some(dir) = self.existing(name) {
            // A volume goes whatever its folders' modes are.
            std::fs::rename(&dir, gone(&dir))?;
        }
        Ok(())
    }
    fn existing(&self, name: &str) -> Option<PathBuf> {
        let made = self.made.lock().unwrap();
        made.iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, dir)| dir.clone())
            .filter(|dir| dir.is_dir())
    }
    fn look(
        &self,
        name: &str,
    ) -> Result<Option<wrapt_sandbox::host::volume::Seen>, wrapt_sandbox::host::volume::VolumeError>
    {
        Ok(self
            .existing(name)
            .map(|path| wrapt_sandbox::host::volume::Seen {
                path,
                exposed: self.exposed(name),
            }))
    }
    fn release(&self, name: &str) -> Result<bool, wrapt_sandbox::host::volume::VolumeError> {
        if self.busy.load(Ordering::SeqCst) {
            return Ok(false);
        }
        self.unmount(name).map(|()| true)
    }
}

/// A runner on a [`TestVolume`].
fn on_test_volume() -> (Fx, Arc<TestVolume>) {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    write_fake_threadd(&tmp.path().join("fake-threadd"));
    let volume = Arc::new(TestVolume {
        base: tmp.path().join("mem"),
        made: std::sync::Mutex::default(),
        old: AtomicBool::new(false),
        busy: AtomicBool::new(false),
    });
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    let d = HostDeps {
        exec: exec.clone(),
        scan: Arc::new(PsScan::new(exec)),
        volume: volume.clone(),
        sockets: Arc::new(OpenSockets::default()),
    };
    let provider = HostProvider::with_deps(base_settings(tmp.path(), enabled()), d);
    (Fx { tmp, provider }, volume)
}

/// The login volume used to stay mounted until the Mac restarted: nothing ever ejected it. It
/// goes when nobody uses it, and the next thread gets a new one.
#[test]
fn the_login_volume_goes_when_nobody_uses_it() {
    let (fx, volume) = on_test_volume();
    fx.provider.release_unused();
    let dir = fx.provider.codex_logins_dir().unwrap();

    // A program uses it (macOS says so).
    volume.busy.store(true, Ordering::SeqCst);
    fx.provider.release_unused();
    assert!(dir.is_dir());
    assert_eq!(fx.provider.codex_logins_dir().unwrap(), dir);
    volume.busy.store(false, Ordering::SeqCst);

    // What a closed login leaves (no credential), and a folder of macOS that nobody may list.
    std::fs::create_dir_all(dir.join("0a1b-r1/holders")).unwrap();
    std::fs::write(dir.join("0a1b-r1/newest.json"), "{}").unwrap();
    let trash = dir.join(".Trashes");
    std::fs::create_dir(&trash).unwrap();
    let mode = |dir: &Path, mode| {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(&trash, 0o300);
    fx.provider.release_unused();
    assert!(!dir.exists());
    mode(&gone(&dir).join(".Trashes"), 0o700);
    assert_ne!(fx.provider.codex_logins_dir().unwrap(), dir);
}

/// After a crash a login file can be left, newer than the one the server holds (Codex replaces
/// its login when it refreshes it). It waits for the next Codex thread, as ADR-0054 says.
#[test]
fn a_login_file_left_by_a_crash_keeps_the_login_volume() {
    let (fx, _volume) = on_test_volume();
    let dir = fx.provider.codex_logins_dir().unwrap();
    let file = dir.join("0a1b-r1/auth.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}").unwrap();
    fx.provider.release_unused();
    assert!(file.is_file());
    std::fs::remove_file(&file).unwrap();
    fx.provider.release_unused();
    assert!(!dir.exists());
}

/// A runner with `volume`, in `tmp`.
fn on_volume(
    tmp: &Path,
    volume: Arc<dyn wrapt_sandbox::host::volume::RuntimeVolume>,
) -> HostProvider {
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    let d = HostDeps {
        exec: exec.clone(),
        scan: Arc::new(PsScan::new(exec)),
        volume,
        sockets: Arc::new(OpenSockets::default()),
    };
    HostProvider::with_deps(base_settings(tmp, enabled()), d)
}

/// A mount table that cannot be read says nothing about the login volume: it is not ejected
/// with the login that a crash left on it.
#[test]
fn an_unreadable_mount_table_never_costs_the_login_volume() {
    use crate::host_volume::FakeMac;
    let tmp = tempfile::tempdir().unwrap();
    let mac = FakeMac::new();
    let provider = on_volume(tmp.path(), Arc::new(mac.volume(&tmp.path().join("state"))));
    // Its place does not exist on this computer, so whether a login is left cannot be told.
    provider.codex_logins_dir().unwrap();
    for unreadable in [0, 1, 2] {
        mac.set(|mac| mac.unreadable = unreadable);
        provider.release_unused();
        assert!(mac.detached().is_empty(), "unreadable {unreadable} times");
        mac.set(|mac| mac.unreadable = 0);
    }
}

/// And a volume that others can read is not taken for a private one, which the next thread
/// would replace under a running one.
#[test]
fn an_unreadable_mount_table_never_replaces_a_login_volume_in_use() {
    use crate::host_volume::FakeMac;
    let tmp = tempfile::tempdir().unwrap();
    let mac = FakeMac::new();
    let provider = on_volume(tmp.path(), Arc::new(mac.volume(&tmp.path().join("state"))));
    let record = tmp.path().join("state/ram/codex.logins.dev");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    let old = "/Volumes/wp-codex.logins-0123456789";
    mac.foreign("/dev/disk77", old);
    mac.set(|mac| mac.disks.get_mut("/dev/disk77").unwrap().in_use = true);
    std::fs::write(record, format!("/dev/disk77\n{old}\n")).unwrap();
    for unreadable in [0, 1] {
        mac.set(|mac| mac.unreadable = unreadable);
        assert!(provider.codex_logins_dir().is_err());
        assert!(mac.disk("/dev/disk77").is_some(), "{unreadable}");
    }
}

/// The same on Linux, where the kind of the file system is what can be unreadable.
#[test]
fn an_unknown_file_system_never_costs_the_login_directory() {
    struct Probe(Arc<AtomicBool>);
    impl wrapt_sandbox::host::policy::FsTypeProbe for Probe {
        fn fs_type(&self, _: &Path) -> Option<String> {
            (!self.0.load(Ordering::SeqCst)).then(|| "tmpfs".to_owned())
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let unknown = Arc::new(AtomicBool::new(false));
    let base = tmp.path().join("mem");
    std::fs::create_dir(&base).unwrap();
    let provider = on_volume(
        tmp.path(),
        Arc::new(wrapt_sandbox::host::volume::DirVolume::new(
            Arc::new(DirectUser),
            vec![base],
            Arc::new(Probe(unknown.clone())),
            &tmp.path().join("state"),
        )),
    );
    let file = provider
        .codex_logins_dir()
        .unwrap()
        .join("0a1b-r1/auth.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}").unwrap();
    unknown.store(true, Ordering::SeqCst);
    provider.release_unused();
    assert!(file.is_file());
}

/// A thread that runs keeps it, also an idle one that has no file open there.
#[tokio::test]
async fn a_running_thread_keeps_the_login_volume() {
    let (fx, _volume) = on_test_volume();
    let (m, ws, _) = up(&fx, "th-a").await;
    let dir = fx.provider.codex_logins_dir().unwrap();
    fx.provider.release_unused();
    assert!(dir.is_dir());
    fx.provider.detach(&m, &ws.id).await.unwrap();
    fx.provider.release_unused();
    assert!(!dir.exists());
}

/// A login volume from before 2026-12-20, which other accounts can read, goes even with a login
/// file on it. While a thread still runs on it, no other thread starts: it would put its login
/// there.
#[tokio::test]
async fn an_old_login_volume_is_replaced_and_takes_no_new_login() {
    let (fx, volume) = on_test_volume();
    let dir = fx.provider.codex_logins_dir().unwrap();
    let file = dir.join("0a1b-r1/auth.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}").unwrap();
    volume.old.store(true, Ordering::SeqCst);
    fx.provider.release_unused();
    assert!(!dir.exists());

    volume.old.store(false, Ordering::SeqCst);
    let (a, ws_a, _) = up(&fx, "th-a").await;
    let dir = fx.provider.codex_logins_dir().unwrap();
    volume.old.store(true, Ordering::SeqCst);
    fx.provider.set_context("th-b", ctx(1, Some(1)));
    let b = fx
        .provider
        .claim(&claim_req("th-b-c", "th-b"))
        .await
        .unwrap();
    let ws_b = fx
        .provider
        .create_workspace(&ws_req("th-b-w", "th-b"))
        .await
        .unwrap();
    let refused = code(&fx.provider.attach(&b, &ws_b.id).await.unwrap_err());
    assert!(
        refused.contains(&format!("{REFUSED_PREFIX}codex_logins_not_private")),
        "{refused}"
    );
    assert!(dir.is_dir(), "the running thread keeps it");
    assert!(alive(pid_of(&fx, "th-a")));

    fx.provider.detach(&a, &ws_a.id).await.unwrap();
    fx.provider.attach(&b, &ws_b.id).await.unwrap();
    assert!(!dir.exists());
    assert!(fx.provider.codex_logins_dir().unwrap().is_dir());
}

#[tokio::test]
async fn two_sandboxes_run_in_separate_directories_with_separate_ports() {
    let fx = fixture();
    let (_, _, a) = up(&fx, "th-a").await;
    let (_, _, b) = up(&fx, "th-b").await;
    assert_ne!(a.id, b.id);
    let ports: Vec<String> = ["th-a", "th-b"]
        .iter()
        .map(|s| {
            let argv = std::fs::read_to_string(
                fx.provider.runtime_dir(s).unwrap().join("threadd/argv.txt"),
            )
            .unwrap();
            argv.lines()
                .find(|l| l.starts_with("127.0.0.1:"))
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_ne!(ports[0], ports[1]);
    assert_ne!(
        fx.provider.runtime_dir("th-a"),
        fx.provider.runtime_dir("th-b")
    );
    let (pa, pb) = (pid_of(&fx, "th-a"), pid_of(&fx, "th-b"));
    // Detaching one leaves the other running.
    let inv = fx.provider.inventory().await.unwrap();
    assert!(inv.machines.iter().all(|m| m.running));
    let ws_a = inv
        .workspaces
        .iter()
        .find(|w| w.sandbox.as_str() == "th-a")
        .unwrap()
        .id
        .clone();
    fx.provider.detach(&a, &ws_a).await.unwrap();
    wait_gone(pa);
    assert!(alive(pb));
}

#[tokio::test]
async fn attach_exclusivity_holds_across_providers_over_the_same_root() {
    let fx = fixture();
    let (_, ws, _) = up(&fx, "th-1").await;
    fx.provider.set_context("th-2", ctx(1, Some(1)));
    let other = fx
        .provider
        .claim(&claim_req("tok-other", "th-2"))
        .await
        .unwrap();
    let restarted = {
        let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
        let mut s = base_settings(fx.tmp.path(), enabled());
        s.driver_command = Some("true".into());
        let p = HostProvider::with_deps(
            s,
            deps(
                fx.tmp.path(),
                exec.clone(),
                Arc::new(PsScan::new(exec)),
                OpenSockets::default(),
            ),
        );
        p.set_context("th-2", ctx(1, Some(1)));
        p
    };
    assert!(matches!(
        restarted.attach(&other, &ws.id).await,
        Err(SandboxError::Conflict(_))
    ));
}

#[tokio::test]
async fn detach_stops_the_tree_and_removes_runtime_files_but_keeps_the_workspace() {
    let fx = fixture();
    let (m, ws, _) = up(&fx, "th-1").await;
    let run = fx.provider.run_dir("th-1").unwrap();
    std::fs::write(run.join("workspace/keep.txt"), "kept").unwrap();
    let mem = fx.provider.runtime_dir("th-1").unwrap();
    let pid = pid_of(&fx, "th-1");
    let path: RuntimePath = "/run/wrapt/codex-auth/auth.json".parse().unwrap();
    fx.provider
        .put_runtime_file(
            &m,
            RuntimeFile::new(
                path.clone(),
                RuntimeOwner::Dev,
                0o600,
                b"fictional-secret".to_vec().into(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    fx.provider.detach(&m, &ws.id).await.unwrap();
    wait_gone(pid);
    assert!(!mem.exists(), "the memory directory is removed");
    assert!(run.join("workspace/keep.txt").is_file());
    fx.provider.detach(&m, &ws.id).await.unwrap();
    // Re-attach starts a fresh daemon without the old runtime file.
    let again = fx.provider.attach(&m, &ws.id).await.unwrap();
    assert_eq!(again.id, m.id);
    assert!(
        !fx.provider
            .runtime_dir("th-1")
            .unwrap()
            .join("codex-auth/auth.json")
            .exists()
    );
}

#[tokio::test]
async fn terminate_stops_a_still_attached_machine_and_keeps_the_workspace() {
    let fx = fixture();
    let (m, ws, _) = up(&fx, "th-1").await;
    let pid = pid_of(&fx, "th-1");
    fx.provider.terminate(&m).await.unwrap();
    wait_gone(pid);
    fx.provider.terminate(&m).await.unwrap();
    let inv = fx.provider.inventory().await.unwrap();
    assert!(inv.machines.is_empty());
    assert_eq!(inv.workspaces.len(), 1);
    assert!(inv.workspaces[0].attached_to.is_none());
    // The workspace outlives the machine: a fresh claim attaches it again.
    fx.provider.set_context("th-1", ctx(2, Some(1)));
    let next = fx
        .provider
        .claim(&claim_req("tok-next", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&next, &ws.id).await.unwrap();
}

// ---- runtime files (B1) ----

#[tokio::test]
async fn runtime_files_land_under_the_memory_volume_and_never_in_the_workspace() {
    let fx = fixture();
    let early = fx.provider.claim(&claim_req("tok-early", "th-1")).await;
    assert!(early.is_err());
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let path: RuntimePath = "/run/wrapt/tunnel/key.pem".parse().unwrap();
    let file = || {
        RuntimeFile::new(
            path.clone(),
            RuntimeOwner::Root,
            0o600,
            b"fictional-secret-key".to_vec().into(),
        )
        .unwrap()
    };
    assert!(
        matches!(
            fx.provider.put_runtime_file(&m, file()).await,
            Err(SandboxError::Conflict(_))
        ),
        "before attach"
    );
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    fx.provider.put_runtime_file(&m, file()).await.unwrap();
    let mem = fx.provider.runtime_dir("th-1").unwrap();
    let written = mem.join("tunnel/key.pem");
    assert_eq!(std::fs::read(&written).unwrap(), b"fictional-secret-key");
    assert_eq!(
        std::fs::metadata(&written).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let run = fx.provider.run_dir("th-1").unwrap();
    let leaked = std::process::Command::new("grep")
        .args(["-rl", "fictional-secret-key"])
        .arg(&run)
        .output()
        .unwrap();
    assert!(
        leaked.stdout.is_empty(),
        "the secret is in the run directory"
    );
    fx.provider
        .remove_runtime_files(&m, &[path.clone(), "/run/wrapt/absent".parse().unwrap()])
        .await
        .unwrap();
    fx.provider
        .remove_runtime_files(&m, std::slice::from_ref(&path))
        .await
        .unwrap();
    assert!(!written.exists());
}

#[tokio::test]
async fn a_host_without_a_memory_backed_directory_refuses_to_start() {
    // No fallback to the run directory: a disk-backed probe means refuse.
    struct Disk;
    impl FsTypeProbe for Disk {
        fn fs_type(&self, _: &Path) -> Option<String> {
            Some("apfs".into())
        }
    }
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    write_fake_threadd(&tmp.path().join("fake-threadd"));
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    std::fs::create_dir_all(tmp.path().join("mem")).unwrap();
    let d = HostDeps {
        exec: exec.clone(),
        scan: Arc::new(PsScan::new(exec)),
        volume: Arc::new(DirVolume::new(
            Arc::new(DirectUser),
            vec![tmp.path().join("mem")],
            Arc::new(Disk),
            &tmp.path().join("volumes"),
        )),
        sockets: Arc::new(OpenSockets::default()),
    };
    let p = HostProvider::with_deps(base_settings(tmp.path(), enabled()), d);
    p.set_context("th-1", ctx(1, Some(1)));
    let e = p.claim(&claim_req("tok-1", "th-1")).await.unwrap_err();
    assert!(code(&e).contains("no_memory_backed_runtime_dir"), "{e}");
}

// ---- worktrees through attach and delete_workspace ----

fn git(dir: &Path, home: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Ana Example")
        .env("GIT_AUTHOR_EMAIL", "ana@wrapt.example")
        .env("GIT_COMMITTER_NAME", "Ana Example")
        .env("GIT_COMMITTER_EMAIL", "ana@wrapt.example")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn make_remote(tmp: &Path) {
    let seed = tmp.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, tmp, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README.md"), "fictional\n").unwrap();
    git(&seed, tmp, &["add", "."]);
    git(&seed, tmp, &["commit", "-q", "-m", "seed"]);
    let bare = tmp.join("remotes/acme/widgets.git");
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    git(
        tmp,
        tmp,
        &[
            "clone",
            "-q",
            "--bare",
            &seed.to_string_lossy(),
            &bare.to_string_lossy(),
        ],
    );
}

fn git_present() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tokio::test]
async fn attach_makes_the_worktree_and_delete_workspace_leaves_nothing_behind() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let fx = fixture();
    make_remote(fx.tmp.path());
    let spec = RepoSpec {
        repo: "acme/widgets".into(),
        branch: "feature-x".into(),
        base_branch: "main".into(),
        created_branch: true,
        start_from: None,
    };
    let mut c = ctx(1, Some(1));
    c.repos = vec![spec];
    fx.provider.set_context("th-1", c);
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    let run = fx.provider.run_dir("th-1").unwrap();
    let dir = run.join("workspace/widgets");
    let home = fx.tmp.path();
    assert_eq!(
        git(&dir, home, &["branch", "--show-current"]),
        "workplace/th-1"
    );
    assert!(dir.join("README.md").is_file());
    // A branch the core named but that does not exist upstream: the push goes to that name.
    assert_eq!(
        git(
            &dir,
            home,
            &["config", "--worktree", "branch.workplace/th-1.merge"]
        ),
        "refs/heads/feature-x"
    );
    let cache = fx.tmp.path().join("root/cache/acme/widgets.git");
    assert!(git(&cache, home, &["worktree", "list"]).contains("th-1"));
    // Attach again after a detach does not redo the worktree.
    fx.provider.detach(&m, &ws.id).await.unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    assert_eq!(
        git(&dir, home, &["branch", "--show-current"]),
        "workplace/th-1"
    );
    fx.provider.detach(&m, &ws.id).await.unwrap();
    // delete_workspace: no worktree, no private branch, no directory, no state.
    fx.provider.delete_workspace(&ws.id).await.unwrap();
    assert!(!run.exists());
    assert!(!git(&cache, home, &["worktree", "list"]).contains("th-1"));
    assert!(git(&cache, home, &["branch", "--list", "workplace/*"]).is_empty());
    assert!(fx.provider.inventory().await.unwrap().workspaces.is_empty());
    fx.provider.delete_workspace(&ws.id).await.unwrap();
}

/// Attaches `acme/widgets` with the work branch `branch` and `created_branch = false` (a thread
/// continued from another one's work branch, OV4e D7) and returns the worktree directory.
async fn attach_continued(fx: &Fx, branch: &str) -> PathBuf {
    let mut c = ctx(1, Some(1));
    c.repos = vec![RepoSpec {
        repo: "acme/widgets".into(),
        branch: branch.into(),
        base_branch: "main".into(),
        created_branch: false,
        start_from: None,
    }];
    fx.provider.set_context("th-1", c);
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    fx.provider
        .run_dir("th-1")
        .unwrap()
        .join("workspace/widgets")
}

#[tokio::test]
async fn a_work_branch_that_exists_upstream_is_checked_out_with_its_pushed_work() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let fx = fixture();
    make_remote(fx.tmp.path());
    let tmp = fx.tmp.path();
    let seed = tmp.join("seed");
    git(&seed, tmp, &["checkout", "-q", "-b", "th-12/fix"]);
    std::fs::write(seed.join("pushed.txt"), "pushed work\n").unwrap();
    git(&seed, tmp, &["add", "."]);
    git(&seed, tmp, &["commit", "-q", "-m", "pushed"]);
    let bare = tmp.join("remotes/acme/widgets.git");
    git(
        &seed,
        tmp,
        &["push", "-q", &bare.to_string_lossy(), "th-12/fix"],
    );
    let dir = attach_continued(&fx, "th-12/fix").await;
    assert!(dir.join("pushed.txt").is_file(), "the pushed work is kept");
    assert_eq!(
        git(
            &dir,
            tmp,
            &["config", "--worktree", "branch.workplace/th-1.merge"]
        ),
        "refs/heads/th-12/fix"
    );
}

#[tokio::test]
async fn a_work_branch_that_is_not_upstream_starts_from_the_base_and_pushes_to_its_name() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    // Never pushed, or deleted after a merge: the same.
    let fx = fixture();
    make_remote(fx.tmp.path());
    let dir = attach_continued(&fx, "th-12/never-pushed").await;
    assert!(
        dir.join("README.md").is_file(),
        "started from the base branch"
    );
    assert!(!dir.join("pushed.txt").exists());
    assert_eq!(
        git(
            &dir,
            fx.tmp.path(),
            &["config", "--worktree", "branch.workplace/th-1.merge"]
        ),
        "refs/heads/th-12/never-pushed",
        "later pushes go to the work branch's name"
    );
}

/// A second bare remote `acme/<name>` with `main` only.
fn make_second_remote(tmp: &Path, name: &str) {
    let seed = tmp.join(format!("seed-{name}"));
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, tmp, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("README.md"), "fictional\n").unwrap();
    git(&seed, tmp, &["add", "."]);
    git(&seed, tmp, &["commit", "-q", "-m", "seed"]);
    let bare = tmp.join(format!("remotes/acme/{name}.git"));
    git(
        tmp,
        tmp,
        &[
            "clone",
            "-q",
            "--bare",
            &seed.to_string_lossy(),
            &bare.to_string_lossy(),
        ],
    );
}

/// Pushes `release-2` (one extra file) to `acme/widgets`.
fn push_release(tmp: &Path) {
    let seed = tmp.join("seed");
    git(&seed, tmp, &["checkout", "-q", "-b", "release-2"]);
    std::fs::write(seed.join("release.txt"), "release work\n").unwrap();
    git(&seed, tmp, &["add", "."]);
    git(&seed, tmp, &["commit", "-q", "-m", "release"]);
    let bare = tmp.join("remotes/acme/widgets.git");
    git(
        &seed,
        tmp,
        &["push", "-q", &bare.to_string_lossy(), "release-2"],
    );
}

fn two_repo_ctx(start_from: &str) -> HostContext {
    let mut c = ctx(1, Some(1));
    c.repos = ["acme/widgets", "acme/gadgets"]
        .into_iter()
        .map(|repo| RepoSpec {
            repo: repo.into(),
            branch: "t-9/work".into(),
            base_branch: "main".into(),
            created_branch: true,
            start_from: Some(start_from.into()),
        })
        .collect();
    c
}

async fn attach_ctx(fx: &Fx, c: HostContext) -> Result<(), SandboxError> {
    fx.provider.set_context("th-1", c);
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.map(|_| ())
}

#[tokio::test]
async fn a_start_branch_in_one_repository_starts_that_worktree_from_it_and_the_other_from_its_base()
{
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let fx = fixture();
    let tmp = fx.tmp.path();
    make_remote(tmp);
    make_second_remote(tmp, "gadgets");
    push_release(tmp);
    attach_ctx(&fx, two_repo_ctx("release-2")).await.unwrap();
    let run = fx.provider.run_dir("th-1").unwrap();
    let widgets = run.join("workspace/widgets");
    let gadgets = run.join("workspace/gadgets");
    assert!(widgets.join("release.txt").is_file(), "from release-2");
    assert!(
        gadgets.join("README.md").is_file() && !gadgets.join("release.txt").exists(),
        "from main"
    );
    for dir in [&widgets, &gadgets] {
        assert_eq!(
            git(
                dir,
                tmp,
                &["config", "--worktree", "branch.workplace/th-1.merge"]
            ),
            "refs/heads/t-9/work",
            "pushes go to the new branch"
        );
    }
}

#[tokio::test]
async fn a_start_branch_in_an_earlier_attachs_worktree_lets_a_later_attach_start_the_others() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let fx = fixture();
    let tmp = fx.tmp.path();
    make_remote(tmp);
    make_second_remote(tmp, "gadgets");
    push_release(tmp);
    // The first attach makes only widgets' worktree, from release-2.
    let mut first = two_repo_ctx("release-2");
    first.repos.truncate(1);
    fx.provider.set_context("th-1", first);
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    fx.provider.detach(&m, &ws.id).await.unwrap();
    // The next attach also binds gadgets, which has no release-2.
    fx.provider.set_context("th-1", two_repo_ctx("release-2"));
    fx.provider.attach(&m, &ws.id).await.unwrap();
    let run = fx.provider.run_dir("th-1").unwrap();
    let widgets = run.join("workspace/widgets");
    let gadgets = run.join("workspace/gadgets");
    assert!(
        widgets.join("release.txt").is_file(),
        "the worktree is kept"
    );
    assert!(
        gadgets.join("README.md").is_file() && !gadgets.join("release.txt").exists(),
        "from main"
    );
    assert_eq!(
        git(
            &gadgets,
            tmp,
            &["config", "--worktree", "branch.workplace/th-1.merge"]
        ),
        "refs/heads/t-9/work"
    );
}

#[tokio::test]
async fn a_start_branch_no_repository_has_fails_the_attach_before_any_worktree_is_made() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let fx = fixture();
    let tmp = fx.tmp.path();
    make_remote(tmp);
    make_second_remote(tmp, "gadgets");
    let e = attach_ctx(&fx, two_repo_ctx("release-9"))
        .await
        .unwrap_err();
    assert!(
        code(&e).contains("No repository has the branch release-9"),
        "{e}"
    );
    let cache = tmp.join("root/cache/acme/widgets.git");
    assert!(!git(&cache, tmp, &["worktree", "list"]).contains("th-1"));
}

#[tokio::test]
async fn a_missing_repository_fails_the_attach_with_nothing_left_attached() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let fx = fixture();
    let mut c = ctx(1, Some(1));
    c.repos = vec![RepoSpec {
        repo: "acme/absent".into(),
        branch: "main".into(),
        base_branch: "main".into(),
        created_branch: false,
        start_from: None,
    }];
    fx.provider.set_context("th-1", c);
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    let e = fx.provider.attach(&m, &ws.id).await.unwrap_err();
    assert!(code(&e).contains("repository missing"), "{e}");
    let inv = fx.provider.inventory().await.unwrap();
    assert!(inv.machines[0].attached_workspace.is_none() && !inv.machines[0].running);
    assert!(
        fx.provider.runtime_dir("th-1").is_none(),
        "the memory volume was released"
    );
}

// ---- the repo token (OS4d follow-up, OS4b-4 task 4) ----

/// Runs everything through [`DirectUser`] and keeps what each command saw; at a `git fetch` it
/// also records the token file the environment names (present, mode, content).
type FetchSeen = (PathBuf, Option<u32>, Option<String>);

struct Spy {
    inner: DirectUser,
    log: std::sync::Mutex<Vec<Invocation>>,
    at_fetch: std::sync::Mutex<Vec<FetchSeen>>,
}

impl AsUser for Spy {
    fn spawn(
        &self,
        inv: &Invocation,
        log: Option<&Path>,
    ) -> std::io::Result<wrapt_sandbox::host::asuser::Spawned> {
        self.inner.spawn(inv, log)
    }
    fn spawn_piped(&self, inv: &Invocation) -> std::io::Result<std::process::Child> {
        self.inner.spawn_piped(inv)
    }
    fn run(&self, inv: &Invocation) -> std::io::Result<wrapt_sandbox::host::asuser::Output> {
        self.log.lock().unwrap().push(inv.clone());
        if inv.program == "git"
            && inv.args.iter().any(|a| a == "fetch")
            && let Some((_, file)) = inv.env.iter().find(|(k, _)| k == "WRAPT_GIT_TOKEN_FILE")
        {
            let path = PathBuf::from(file);
            let mode = std::fs::metadata(&path)
                .ok()
                .map(|m| m.permissions().mode() & 0o777);
            let content = std::fs::read_to_string(&path).ok();
            self.at_fetch.lock().unwrap().push((path, mode, content));
        }
        self.inner.run(inv)
    }
    fn user(&self) -> Option<&str> {
        None
    }
}

fn spied(token: Option<&str>) -> (Fx, Arc<Spy>) {
    spied_with(token, "")
}

/// As [`spied`], with a repository URL template (empty keeps the local `file://` one).
fn spied_with(token: Option<&str>, template: &str) -> (Fx, Arc<Spy>) {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    write_fake_threadd(&tmp.path().join("fake-threadd"));
    let mut s = base_settings(tmp.path(), enabled());
    s.repo_token = token.map(|t| SecretString::from(t.to_owned()));
    if !template.is_empty() {
        s.repo_url_template = template.to_owned();
    }
    let spy = Arc::new(Spy {
        inner: DirectUser,
        log: Default::default(),
        at_fetch: Default::default(),
    });
    let exec: Arc<dyn AsUser> = spy.clone();
    let d = deps(
        tmp.path(),
        exec,
        Arc::new(PsScan::new(Arc::new(DirectUser))),
        OpenSockets::default(),
    );
    (
        Fx {
            tmp,
            provider: HostProvider::with_deps(s, d),
        },
        spy,
    )
}

async fn attach_widgets(fx: &Fx, repo: &str) -> Result<(), SandboxError> {
    let mut c = ctx(1, Some(1));
    c.repos = vec![RepoSpec {
        repo: repo.into(),
        branch: "main".into(),
        base_branch: "main".into(),
        created_branch: false,
        start_from: None,
    }];
    fx.provider.set_context("th-1", c);
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.map(|_| ())
}

fn token_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() && !p.is_symlink() {
                stack.push(p);
            } else if p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().contains("repo-token"))
            {
                found.push(p);
            }
        }
    }
    found
}

#[tokio::test]
async fn a_repo_token_reaches_the_fetch_as_a_0600_file_on_the_memory_volume_and_is_removed() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let marker = "fictional-repo-token-5c1e";
    let (fx, spy) = spied(Some(marker));
    make_remote(fx.tmp.path());
    attach_widgets(&fx, "acme/widgets").await.unwrap();
    // At the fetch: the askpass environment named a file under the memory volume, 0600, holding
    // the token.
    let seen = spy.at_fetch.lock().unwrap().clone();
    assert!(
        !seen.is_empty(),
        "the fetch ran with the token file in its environment"
    );
    for (path, mode, content) in &seen {
        assert!(
            path.starts_with(fx.tmp.path().join("mem")),
            "{}",
            path.display()
        );
        assert_eq!(*mode, Some(0o600));
        assert_eq!(content.as_deref(), Some(marker));
    }
    assert!(spy.log.lock().unwrap().iter().any(|i| {
        i.env
            .iter()
            .any(|(k, v)| k == "GIT_ASKPASS" && v.ends_with("askpass.sh"))
    }));
    // Afterwards the file is gone (and the askpass script too).
    assert!(token_files(fx.tmp.path()).is_empty());
    // The token is in no argument and no environment value, only in the stdin of the one write.
    for inv in spy.log.lock().unwrap().iter() {
        assert!(!inv.args.iter().any(|a| a.contains(marker)), "{inv:?}");
        assert!(!inv.env.iter().any(|(_, v)| v.contains(marker)), "{inv:?}");
        if inv
            .stdin
            .as_deref()
            .is_some_and(|b| String::from_utf8_lossy(b).contains(marker))
        {
            assert_eq!(inv.program, "tee");
        }
    }
    // Nothing in the provider's own output or the cache's git configuration.
    let cache = fx.tmp.path().join("root/cache/acme/widgets.git/config");
    assert!(!std::fs::read_to_string(cache).unwrap().contains(marker));
}

#[tokio::test]
async fn a_failed_fetch_still_removes_the_token_file() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let marker = "fictional-repo-token-8d20";
    let (fx, spy) = spied(Some(marker));
    let e = attach_widgets(&fx, "acme/absent").await.unwrap_err();
    assert!(!format!("{e} {e:?}").contains(marker));
    assert!(!spy.at_fetch.lock().unwrap().is_empty());
    assert!(token_files(fx.tmp.path()).is_empty());
}

#[tokio::test]
async fn without_a_repo_token_the_fetch_is_anonymous() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let (fx, spy) = spied(None);
    make_remote(fx.tmp.path());
    attach_widgets(&fx, "acme/widgets").await.unwrap();
    assert!(spy.at_fetch.lock().unwrap().is_empty());
    for inv in spy.log.lock().unwrap().iter() {
        assert!(
            !inv.env
                .iter()
                .any(|(k, _)| k == "GIT_ASKPASS" || k == "WRAPT_GIT_TOKEN_FILE"),
            "{inv:?}"
        );
    }
    assert!(token_files(fx.tmp.path()).is_empty());
}

/// An existing bare cache whose origin is `origin`, made before the provider runs.
fn seed_cache(tmp: &Path, origin: &str) -> PathBuf {
    let cache = tmp.join("root/cache/acme/widgets.git");
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    git(
        tmp,
        tmp,
        &["init", "--bare", "-q", &cache.to_string_lossy()],
    );
    git(&cache, tmp, &["config", "remote.origin.url", origin]);
    git(
        &cache,
        tmp,
        &[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/upstream/*",
        ],
    );
    cache
}

fn fetch_index(log: &[Invocation]) -> Option<usize> {
    log.iter()
        .position(|i| i.program == "git" && i.args.iter().any(|a| a == "fetch"))
}

#[tokio::test]
async fn b1_an_existing_http_cache_is_repointed_at_the_https_template_before_the_token_fetch() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let marker = "fictional-repo-token-b1a1";
    let (fx, spy) = spied_with(Some(marker), "https://git.wrapt.example/{repo}.git");
    let cache = seed_cache(fx.tmp.path(), "http://git.wrapt.example/acme/widgets.git");
    // The fetch itself fails (no such host); what matters is where it was pointed.
    let _ = attach_widgets(&fx, "acme/widgets").await;
    let log = spy.log.lock().unwrap().clone();
    let fetch = fetch_index(&log).expect("a fetch ran");
    let set_at = log[..fetch].iter().position(|i| {
        i.program == "git"
            && i.args
                .iter()
                .any(|a| a == "remote.origin.url" || a == "set-url")
            && i.args
                .iter()
                .any(|a| a == "https://git.wrapt.example/acme/widgets.git")
    });
    assert!(
        set_at.is_some(),
        "origin rewritten before the fetch: {log:?}"
    );
    let config = std::fs::read_to_string(cache.join("config")).unwrap();
    assert!(config.contains("https://git.wrapt.example/acme/widgets.git"));
    assert!(!config.contains("http://git.wrapt.example"));
    assert!(!config.contains(marker));
    assert!(token_files(fx.tmp.path()).is_empty());
}

#[tokio::test]
async fn b1_an_http_cache_and_an_http_template_get_no_credentials_at_all() {
    if !git_present() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let (fx, spy) = spied_with(
        Some("fictional-repo-token-b1b2"),
        "http://git.wrapt.example/{repo}.git",
    );
    seed_cache(fx.tmp.path(), "http://git.wrapt.example/acme/widgets.git");
    let _ = attach_widgets(&fx, "acme/widgets").await;
    assert!(spy.at_fetch.lock().unwrap().is_empty());
    for inv in spy.log.lock().unwrap().iter() {
        assert!(
            !inv.env
                .iter()
                .any(|(k, _)| k == "GIT_ASKPASS" || k == "WRAPT_GIT_TOKEN_FILE"),
            "{inv:?}"
        );
    }
}

// ---- inventory, fence, relay ----

#[tokio::test]
async fn inventory_is_observational_and_reports_what_runs() {
    let fx = fixture();
    let (m, ws, _) = up(&fx, "th-1").await;
    let fresh = fx.provider.inventory().await.unwrap();
    let e = &fresh.machines[0];
    assert!(e.running && e.attached_workspace.as_ref() == Some(&ws.id) && e.address.is_some());
    assert_eq!(fresh.workspaces[0].attached_to.as_ref(), Some(&m.id));
    let pid = pid_of(&fx, "th-1");
    // A daemon that died on its own is reported as not running, still attached, and is not
    // restarted or cleaned up by looking.
    let _ = std::process::Command::new("kill")
        .args(["-9", "--", &format!("-{pid}")])
        .output();
    wait_gone(pid);
    let after = fx.provider.inventory().await.unwrap();
    assert!(!after.machines[0].running);
    assert_eq!(after.machines[0].attached_workspace.as_ref(), Some(&ws.id));
    assert!(
        fx.provider.runtime_dir("th-1").is_some(),
        "inventory removed nothing"
    );
    let observed = fx.provider.observed().unwrap();
    assert_eq!(observed.len(), 1);
    assert!(!observed[0].alive);
    // The reconcile path terminates it, guarded; the daemon is restarted by a new attach.
    fx.provider.terminate(&m).await.unwrap();
    assert!(fx.provider.inventory().await.unwrap().machines.is_empty());
}

#[tokio::test]
async fn a_resource_stamped_with_a_newer_epoch_is_not_mutated_by_an_old_owner() {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    write_fake_threadd(&tmp.path().join("fake-threadd"));
    let make = |epoch: u64| {
        let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
        let p = HostProvider::with_deps(
            base_settings(tmp.path(), enabled()),
            deps(
                tmp.path(),
                exec.clone(),
                Arc::new(PsScan::new(exec)),
                OpenSockets::default(),
            ),
        )
        .with_epoch(EpochCell::with(epoch));
        p.set_context("th-1", ctx(1, Some(1)));
        p
    };
    let (old, new) = (make(1), make(2));
    let m = new.claim(&claim_req("tok-1", "th-1")).await.unwrap();
    let ws = new.create_workspace(&ws_req("ws-1", "th-1")).await.unwrap();
    for e in [
        old.attach(&m, &ws.id).await.map(|_| ()).unwrap_err(),
        old.detach(&m, &ws.id).await.unwrap_err(),
        old.terminate(&m).await.unwrap_err(),
        old.delete_workspace(&ws.id).await.unwrap_err(),
    ] {
        assert!(matches!(e, SandboxError::Conflict(_)), "{e}");
    }
    // The new owner, and an unfenced one, are not refused.
    new.attach(&m, &ws.id).await.unwrap();
    new.terminate(&m).await.unwrap();
}

#[tokio::test]
async fn the_relay_opens_wrapt_threadd_relay_in_the_runtime_directory() {
    let fx = fixture();
    let (_, _, attached) = up(&fx, "th-1").await;
    let mut session = fx.provider.open(&attached).await.unwrap();
    session.tx.send("{\"t\":\"hello\"}".into()).await.unwrap();
    let got = tokio::time::timeout(std::time::Duration::from_secs(5), session.rx.recv())
        .await
        .unwrap();
    assert_eq!(
        got.as_deref(),
        Some("{\"t\":\"hello\"}"),
        "the fake relay echoes"
    );
    // Not attached: no relay.
    fx.provider.set_context("th-2", ctx(1, Some(1)));
    let loose = fx
        .provider
        .claim(&claim_req("tok-2", "th-2"))
        .await
        .unwrap();
    assert!(matches!(
        fx.provider.open(&loose).await,
        Err(SandboxError::Conflict(_))
    ));
}

// ---- agent_user: every operation through the executor (M3) ----

struct FakeScan(Arc<AtomicBool>);
impl ProcScan for FakeScan {
    fn orphans_in(&self, _dir: &Path) -> std::io::Result<Vec<u32>> {
        Ok(Vec::new())
    }
    fn scan(&self, _tag: &SandboxTag) -> std::io::Result<Vec<ProcEntry>> {
        Ok(if self.0.load(Ordering::SeqCst) {
            vec![ProcEntry {
                pid: 4_000_000,
                ppid: 1,
                pgid: 4_000_000,
                sid: None,
                zombie: false,
                tagged: true,
                start: String::new(),
            }]
        } else {
            Vec::new()
        })
    }
}

#[tokio::test]
async fn with_an_agent_user_every_agent_side_operation_goes_through_the_executor() {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    let exec = Arc::new(RecordingUser::with_responder(
        Some("agent"),
        move |inv: &Invocation| {
            if inv.program == "kill" {
                flag.store(false, Ordering::SeqCst);
            }
            wrapt_sandbox::host::asuser::Output::default()
        },
    ));
    let mut s = base_settings(
        tmp.path(),
        HostConfig {
            agent_user: Some("agent".into()),
            ..enabled()
        },
    );
    s.driver_command = Some("true".into());
    s.wait_for_socket = false;
    // No acknowledgement is needed when an agent user is set.
    s.config.acknowledge_server_user = false;
    let p = HostProvider::with_deps(
        s,
        deps(
            tmp.path(),
            exec.clone(),
            Arc::new(FakeScan(running)),
            OpenSockets::default(),
        ),
    )
    .with_identity(Arc::new(FixedIdentity(Some(identity(
        1001,
        Path::new("/tmp/wp-agent-home"),
    )))));
    assert_eq!(p.runs_as(), "agent");
    assert_eq!(p.os_user(), "agent");
    p.set_context("th-1", ctx(1, Some(1)));
    let m = p.claim(&claim_req("tok-1", "th-1")).await.unwrap();
    let ws = p.create_workspace(&ws_req("ws-1", "th-1")).await.unwrap();
    p.attach(&m, &ws.id).await.unwrap();
    p.detach(&m, &ws.id).await.unwrap();
    let calls: Vec<String> = exec
        .invocations()
        .iter()
        .map(|i| format!("{} {}", i.program, i.args.join(" ")))
        .collect();
    let run = tmp
        .path()
        .join("root/run/th-1")
        .to_string_lossy()
        .into_owned();
    assert!(
        calls.iter().any(|c| c == &format!("mkdir -p -m 700 {run}")),
        "{calls:#?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("tee ") && c.contains("threadd.json")),
        "{calls:#?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.contains("fake-threadd serve --repositories-present")),
        "{calls:#?}"
    );
    assert!(
        calls.iter().any(|c| c.starts_with("kill ")),
        "the stop signals as the agent: {calls:#?}"
    );
    // The controller itself never wrote into the agent's run directory.
    assert!(
        !Path::new(&run).exists(),
        "the recording executor made no directory, so the controller did not either"
    );
}

// ---- the worker path (M1) ----

#[tokio::test]
async fn through_the_worker_a_policy_refusal_is_a_typed_failure_and_no_host_operation_happens() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let fx = fixture();
    let provider = Arc::new(fx.provider.clone());
    let core = CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap();
    // The hook is wired: the worker tells the provider about the command first. Today's
    // command carries no member count, so the claim is refused before anything is created.
    let mut w = Worker::new(
        provider.clone(),
        provider.clone(),
        core.clone(),
        Default::default(),
    )
    .with_context(Some(provider.clone()));
    w.converge(f.command()).await.unwrap();
    let failed = f
        .states()
        .into_iter()
        .find_map(|s| s.error)
        .expect("a failure was reported");
    // Not `provider`: the core takes that for a retry, and the thread would stay "starting".
    assert_eq!(
        failed.class,
        wrapt_threads_api::internal::ReportErrorClass::Boot
    );
    assert!(!failed.retryable, "a refusal is not retried");
    assert!(
        failed.detail.starts_with("instance_members_unknown:"),
        "{}",
        failed.detail
    );
    assert!(
        !fx.tmp.path().join("root/state").exists(),
        "no claim, no machine"
    );
    assert!(!fx.tmp.path().join("root/run").exists(), "no directory");
    // Without the hook the provider has no command context and refuses just the same.
    let fx2 = fixture();
    let provider = Arc::new(fx2.provider.clone());
    let g = fake_core::FakeCore::start(fixtures::command()).await;
    let core = CoreClient::new(&g.url, SecretString::from("fictional-token")).unwrap();
    let mut bare = Worker::new(provider.clone(), provider, core, Default::default());
    bare.converge(g.command()).await.unwrap();
    let failed = g
        .states()
        .into_iter()
        .find_map(|s| s.error)
        .expect("a failure was reported");
    assert!(
        failed.detail.starts_with("no_command_context:"),
        "{}",
        failed.detail
    );
    assert!(!fx2.tmp.path().join("root/run").exists());
}

#[test]
fn guest_link_and_provider_are_one_object_for_the_profile() {
    fn is_both<T: SandboxProvider + GuestLink + CommandContext + 'static>() {}
    is_both::<HostProvider>();
}

// ---- the agent account ----

struct FixedIdentity(Option<AgentIdentity>);
impl IdentityLookup for FixedIdentity {
    fn lookup(&self, user: &str) -> Option<AgentIdentity> {
        self.0.clone().map(|mut i| {
            i.user = user.to_owned();
            i
        })
    }
}

fn identity(uid: u32, home: &Path) -> AgentIdentity {
    AgentIdentity {
        user: "agent".into(),
        uid,
        home: home.to_path_buf(),
    }
}

struct AgentFx {
    tmp: tempfile::TempDir,
    exec: Arc<RecordingUser>,
    provider: HostProvider,
}

/// A provider whose agent side is a recording executor and whose account is `ident`.
fn agent_fixture(
    ident: Option<AgentIdentity>,
    sockets: OpenSockets,
    tweak: impl FnOnce(&mut HostSettings),
) -> AgentFx {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    let running = Arc::new(AtomicBool::new(true));
    let flag = running.clone();
    let exec = Arc::new(RecordingUser::with_responder(
        Some("agent"),
        move |inv: &Invocation| {
            if inv.program == "kill" {
                flag.store(false, Ordering::SeqCst);
            }
            wrapt_sandbox::host::asuser::Output::default()
        },
    ));
    let mut s = base_settings(
        tmp.path(),
        HostConfig {
            agent_user: Some("agent".into()),
            ..enabled()
        },
    );
    s.wait_for_socket = false;
    s.config.acknowledge_server_user = false;
    tweak(&mut s);
    let provider = HostProvider::with_deps(
        s,
        deps(
            tmp.path(),
            exec.clone(),
            Arc::new(FakeScan(running)),
            sockets,
        ),
    )
    .with_identity(Arc::new(FixedIdentity(ident)));
    AgentFx {
        tmp,
        exec,
        provider,
    }
}

#[tokio::test]
async fn b1_an_agent_account_with_uid_zero_or_no_account_is_refused_before_anything_runs() {
    // An account that is root by uid but not by name passes the name check.
    let home = PathBuf::from("/tmp/wp-b1-home");
    let zero = agent_fixture(Some(identity(0, &home)), OpenSockets::default(), |_| {});
    zero.provider.set_context("th-1", ctx(1, Some(1)));
    let e = zero
        .provider
        .claim(&claim_req("t", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("agent_user_is_root"), "{e}");
    assert!(
        zero.exec.invocations().is_empty(),
        "nothing ran as the account: {:?}",
        zero.exec.invocations()
    );
    // An account the system cannot resolve is refused too, not run as.
    let none = agent_fixture(None, OpenSockets::default(), |_| {});
    none.provider.set_context("th-1", ctx(1, Some(1)));
    let e = none
        .provider
        .claim(&claim_req("t", "th-1"))
        .await
        .unwrap_err();
    assert!(code(&e).contains("agent_user_unresolved"), "{e}");
    assert!(none.exec.invocations().is_empty());
    // An ordinary account passes.
    let ok = agent_fixture(Some(identity(1001, &home)), OpenSockets::default(), |_| {});
    ok.provider.set_context("th-1", ctx(1, Some(1)));
    ok.provider.claim(&claim_req("t", "th-1")).await.unwrap();
}

#[tokio::test]
async fn b2_container_sockets_are_looked_for_in_the_agents_own_home_and_runtime_directory() {
    let home = PathBuf::from("/tmp/wp-b2-home");
    for socket in [
        home.join(".docker/run/docker.sock"),
        PathBuf::from("/run/user/4242/docker.sock"),
        PathBuf::from("/run/user/4242/podman/podman.sock"),
    ] {
        // The controller's own environment names none of these: no socket is configured.
        let fx = agent_fixture(
            Some(identity(4242, &home)),
            OpenSockets(vec![socket.clone()]),
            |s| s.sockets = Vec::new(),
        );
        fx.provider.set_context("th-1", ctx(1, Some(1)));
        let e = fx
            .provider
            .claim(&claim_req("t", "th-1"))
            .await
            .unwrap_err();
        assert!(
            code(&e).contains("container_socket_accessible"),
            "{socket:?}: {e}"
        );
    }
    // The same host with nothing reachable claims.
    let fx = agent_fixture(Some(identity(4242, &home)), OpenSockets::default(), |s| {
        s.sockets = Vec::new();
    });
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    fx.provider.claim(&claim_req("t", "th-1")).await.unwrap();
}

// ---- dedicated-user directories ----

fn calls_of(exec: &RecordingUser) -> Vec<String> {
    exec.invocations()
        .iter()
        .map(|i| format!("{} {}", i.program, i.args.join(" ")))
        .collect()
}

fn position(calls: &[String], needle: &str) -> usize {
    calls
        .iter()
        .position(|c| c.contains(needle))
        .unwrap_or_else(|| panic!("no call containing {needle:?}: {calls:#?}"))
}

#[test]
fn m1_the_volume_is_created_and_probed_as_the_agent_not_the_controller() {
    let tmp = tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap();
    let mem = tmp.path().join("mem");
    let exec = Arc::new(RecordingUser::new(Some("agent")));
    let volume = DirVolume::new(
        exec.clone(),
        vec![mem.clone()],
        Arc::new(Tmpfs),
        &tmp.path().join("volumes"),
    );
    use wrapt_sandbox::host::volume::RuntimeVolume;
    let dir = volume.mount("th-1").unwrap();
    let calls = calls_of(&exec);
    assert!(
        calls
            .iter()
            .any(|c| c == &format!("mkdir -m 700 {}", dir.display())),
        "{calls:#?}"
    );
    // The controller made nothing: the agent's 0700 directory is not the controller's to see.
    assert!(!dir.exists(), "the controller did not create {dir:?}");
    // The existence probe asks as the agent (the recorder answers every command with success).
    assert_eq!(volume.existing("th-1"), Some(dir.clone()));
    assert!(
        calls_of(&exec)
            .iter()
            .any(|c| c == &format!("test -d {}", dir.display())),
        "{:#?}",
        calls_of(&exec)
    );
    // Unmount probes and removes as the agent too.
    volume.unmount("th-1").unwrap();
    let calls = calls_of(&exec);
    assert!(
        calls
            .iter()
            .any(|c| c == &format!("rm -rf {}", dir.display())),
        "{calls:#?}"
    );
}

#[tokio::test]
async fn m1_with_an_agent_user_the_controller_opens_only_the_shared_roots_and_the_rest_is_the_agents()
 {
    let fx = agent_fixture(
        Some(identity(1001, Path::new("/tmp/wp-m1-home"))),
        OpenSockets::default(),
        |s| s.wait_for_socket = true,
    );
    let repo_ctx = HostContext {
        repos: vec![RepoSpec {
            repo: "acme/app".into(),
            branch: "main".into(),
            base_branch: "main".into(),
            created_branch: false,
            start_from: None,
        }],
        ..ctx(1, Some(1))
    };
    fx.provider.set_context("th-1", repo_ctx);
    let m = fx.provider.claim(&claim_req("t", "th-1")).await.unwrap();
    // The run root is traversable by the agent and each of its directories is for creating in
    // (sticky), made by the controller because it owns the root; the sandbox directory itself
    // is the agent's.
    let root = fx.tmp.path().join("root");
    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(root.clone()), 0o711);
    assert_eq!(mode(root.join("run")), 0o1733);
    assert_eq!(mode(root.join("cache")), 0o1733);
    assert!(!root.join("run/th-1").exists(), "the agent makes its own");
    let ws = fx
        .provider
        .create_workspace(&ws_req("w", "th-1"))
        .await
        .unwrap();
    let _ = fx.provider.attach(&m, &ws.id).await;
    let calls = calls_of(&fx.exec);
    // Order: run directory, volume directory, runtime files, worktree, then the daemon.
    let run = position(
        &calls,
        &format!("mkdir -p -m 700 {}/run/th-1", root.display()),
    );
    let vol = position(&calls, "mem/wrapt-host/th-1");
    let tee = position(&calls, "tee ");
    let probe_cache = position(&calls, "test -e ");
    let daemon = position(&calls, "fake-threadd serve");
    assert!(run < vol && vol < tee && tee < daemon, "{calls:#?}");
    assert!(probe_cache < daemon, "{calls:#?}");
    // Existence checks of agent-owned paths go through the executor.
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("test -e ") && c.ends_with("threadd.sock")),
        "{calls:#?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with("test -e ") && c.ends_with("workspace/app/.git")),
        "{calls:#?}"
    );
}

#[test]
fn m1_the_agents_runtime_directory_is_the_first_volume_candidate() {
    let i = identity(4242, Path::new("/home/agent"));
    assert_eq!(
        DirVolume::candidates_for(Some(&i), Some(Path::new("/run/user/1000"))),
        vec![PathBuf::from("/run/user/4242"), PathBuf::from("/dev/shm")]
    );
    assert_eq!(
        DirVolume::candidates_for(None, Some(Path::new("/run/user/1000"))),
        vec![PathBuf::from("/run/user/1000"), PathBuf::from("/dev/shm")]
    );
}

// ---- systemd scopes ----

fn env_of<'a>(inv: &'a Invocation, key: &str) -> Option<&'a str> {
    inv.env
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn m3_systemd_commands_carry_the_target_users_bus_while_the_workload_env_stays_cleared() {
    let fx = agent_fixture(
        Some(identity(4242, Path::new("/tmp/wp-m3-home"))),
        OpenSockets::default(),
        |s| {
            s.systemd = true;
            s.wait_for_socket = false;
        },
    );
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx.provider.claim(&claim_req("t", "th-1")).await.unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("w", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    fx.provider.detach(&m, &ws.id).await.unwrap();
    let calls = fx.exec.invocations();
    let bus = |inv: &Invocation| {
        assert_eq!(
            env_of(inv, "XDG_RUNTIME_DIR"),
            Some("/run/user/4242"),
            "{inv:?}"
        );
        assert_eq!(
            env_of(inv, "DBUS_SESSION_BUS_ADDRESS"),
            Some("unix:path=/run/user/4242/bus"),
            "{inv:?}"
        );
    };
    let run = calls
        .iter()
        .find(|i| i.program == "systemd-run")
        .expect("the scope is started");
    bus(run);
    // The daemon itself still starts from the cleared environment: the bus variables are for
    // systemd-run only, and `env -i` re-clears what the scope inherits.
    let after = run.args.iter().position(|a| a == "--").unwrap();
    assert_eq!(run.args[after + 1], "env", "{:?}", run.args);
    assert_eq!(run.args[after + 2], "-i");
    assert!(
        !run.args[after..].iter().any(
            |a| a.starts_with("XDG_RUNTIME_DIR=") || a.starts_with("DBUS_SESSION_BUS_ADDRESS=")
        ),
        "{:?}",
        run.args
    );
    let stop = calls
        .iter()
        .find(|i| i.program == "systemctl")
        .expect("the scope is stopped");
    bus(stop);
}

#[tokio::test]
async fn m4_the_scope_gets_the_claimed_machines_limits_not_the_smallest_size() {
    // The host has 4 CPUs and 16 GiB; the claim asks for 4x16 and is reported as such.
    let fx = agent_fixture(
        Some(identity(4242, Path::new("/tmp/wp-m4-home"))),
        OpenSockets::default(),
        |s| {
            s.systemd = true;
            s.wait_for_socket = false;
        },
    );
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx.provider.claim(&claim_req("t", "th-1")).await.unwrap();
    assert_eq!((m.limits.cpus, m.limits.memory_mib), (4, 16384));
    let ws = fx
        .provider
        .create_workspace(&ws_req("w", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    let run = fx
        .exec
        .invocations()
        .into_iter()
        .find(|i| i.program == "systemd-run")
        .unwrap();
    assert!(
        run.args.windows(2).any(|w| w == ["-p", "MemoryMax=16384M"]),
        "{:?}",
        run.args
    );
    assert!(
        run.args.windows(2).any(|w| w == ["-p", "CPUQuota=400%"]),
        "{:?}",
        run.args
    );
}

// ---- agent home and environment ----

#[tokio::test]
async fn m5_codex_finds_its_subscription_credential_through_a_link_into_the_memory_volume() {
    let fx = fixture();
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    let mem = fx.provider.runtime_dir("th-1").unwrap();
    // The driver sets CODEX_HOME to <run>/home/.codex and reads auth.json there.
    let link = fx
        .provider
        .run_dir("th-1")
        .unwrap()
        .join("home/.codex/auth.json");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        mem.join("codex-auth/auth.json"),
        "auth.json is a link into the memory volume"
    );
    // Nothing delivered yet: the link dangles, no credential is on disk.
    assert!(!link.exists());
    let auth: RuntimePath = "/run/wrapt/codex-auth/auth.json".parse().unwrap();
    fx.provider
        .put_runtime_file(
            &m,
            RuntimeFile::new(
                auth,
                RuntimeOwner::Root,
                0o600,
                b"{\"fictional\":\"seat\"}".to_vec().into(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&link).unwrap(), b"{\"fictional\":\"seat\"}");
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink(),
        "still a link after delivery: the credential lives in memory only"
    );
}

/// A host with a toolchain bundle (`<tmp>/tc/1.0.0`) and fake `claude` and `codex` installed in
/// `<tmp>/fakebin`, outside every directory a default would name.
fn bundle_fixture() -> Fx {
    bundle_fixture_with(|_, _| {})
}

/// [`bundle_fixture`], then `tweak` with the temporary directory and the settings.
fn bundle_fixture_with(tweak: impl FnOnce(&Path, &mut HostSettings)) -> Fx {
    fixture_with(
        enabled(),
        |s| {
            let t = s.root.parent().unwrap().to_path_buf();
            let tc = t.join("tc/1.0.0");
            for d in [
                "hooks",
                "skills/claude",
                "skills/codex",
                "plugins",
                "bin",
                "agent-driver/src",
            ] {
                std::fs::create_dir_all(tc.join(d)).unwrap();
            }
            std::fs::write(tc.join("VERSION"), "1.0.0\n").unwrap();
            std::fs::write(tc.join("bin/wrapt"), "#!/bin/sh\n").unwrap();
            std::fs::write(tc.join("agent-driver/src/main.ts"), "").unwrap();
            let fake = t.join("fakebin");
            std::fs::create_dir_all(&fake).unwrap();
            for name in ["claude", "codex"] {
                std::fs::write(fake.join(name), "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(fake.join(name), std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            s.driver_command = None;
            s.toolchain_dir = Some(t.join("tc"));
            s.path_env = format!("{}:/usr/bin:/bin", fake.display());
            tweak(&t, s);
        },
        OpenSockets::default(),
    )
}

fn env_file_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        l.strip_prefix(&format!("{key}="))
            .map(|v| v.trim_matches('"').to_owned())
    })
}

#[tokio::test]
async fn m6_the_agent_environment_has_the_bundles_bin_and_the_mapped_credentials_file() {
    let fx = bundle_fixture();
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    let mem = fx.provider.runtime_dir("th-1").unwrap();
    let base = std::fs::read_to_string(mem.join("environment.base")).unwrap();
    let bin = fx.tmp.path().join("tc/1.0.0/bin");
    let path = env_file_value(&base, "PATH").unwrap();
    assert_eq!(
        path.split(':').next(),
        Some(bin.to_str().unwrap()),
        "the bundle's bin (wp) is first on the agent's PATH: {path}"
    );
    let agent = std::fs::read_to_string(mem.join("agent.env")).unwrap();
    assert_eq!(
        env_file_value(&agent, "WRAPT_AGENT_CREDENTIALS_FILE").as_deref(),
        mem.join("agent-credentials.env").to_str(),
        "the wp wrapper reads the mapped path, not /run/wrapt: {agent}"
    );
}

#[tokio::test]
async fn m7_the_discovered_agent_cli_paths_reach_the_headless_adapters() {
    let fx = bundle_fixture();
    fx.provider.set_context("th-1", ctx(1, Some(1)));
    let m = fx
        .provider
        .claim(&claim_req("tok-1", "th-1"))
        .await
        .unwrap();
    let ws = fx
        .provider
        .create_workspace(&ws_req("ws-1", "th-1"))
        .await
        .unwrap();
    fx.provider.attach(&m, &ws.id).await.unwrap();
    let mem = fx.provider.runtime_dir("th-1").unwrap();
    let agent = std::fs::read_to_string(mem.join("agent.env")).unwrap();
    let fake = fx.tmp.path().join("fakebin");
    // The agent driver reads these variables (images/thread/agent-driver), which threadd layers
    // in from agent.env; the TUI launcher gets the same paths through its flags.
    assert_eq!(
        env_file_value(&agent, "WRAPT_CLAUDE_BINARY").as_deref(),
        fake.join("claude").to_str(),
        "{agent}"
    );
    assert_eq!(
        env_file_value(&agent, "WRAPT_CODEX_BINARY").as_deref(),
        fake.join("codex").to_str(),
        "{agent}"
    );
}

/// ADR-0118, amendment 2026-12-20: a thread runs the first Claude Code that knows the option which keeps
/// the person's own setup out, in chat and in the console. Without one, threadd is told why.
#[tokio::test]
async fn an_old_claude_is_passed_over_and_refused_when_it_is_the_only_one() {
    async fn start(with_pinned: bool) -> (Fx, String, String) {
        let fx = bundle_fixture_with(|t, s| {
            let script = |dir: &str, answer: &str| {
                let dir = t.join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(
                    dir.join("claude"),
                    format!("#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.200 (Claude Code)'; exit; fi\necho \"{answer}\" >&2\nexit 1\n"),
                )
                .unwrap();
                std::fs::set_permissions(
                    dir.join("claude"),
                    std::fs::Permissions::from_mode(0o755),
                )
                .unwrap();
                dir.display().to_string()
            };
            let old = script("old", "error: unknown option '$1'");
            let pinned = script("pinned", "Error: $1 must be an absolute local path");
            let pinned = if with_pinned { pinned } else { String::new() };
            s.path_env = format!("{old}:{pinned}:/usr/bin:/bin");
        });
        fx.provider.set_context("th-1", ctx(1, Some(1)));
        let m = fx
            .provider
            .claim(&claim_req("tok-1", "th-1"))
            .await
            .unwrap();
        let ws = fx
            .provider
            .create_workspace(&ws_req("ws-1", "th-1"))
            .await
            .unwrap();
        fx.provider.attach(&m, &ws.id).await.unwrap();
        let mem = fx.provider.runtime_dir("th-1").unwrap();
        let env = std::fs::read_to_string(mem.join("agent.env")).unwrap();
        let argv = std::fs::read_to_string(mem.join("threadd/argv.txt")).unwrap();
        (
            fx,
            env_file_value(&env, "WRAPT_CLAUDE_BINARY").unwrap(),
            argv,
        )
    }
    let (fx, chat, argv) = start(true).await;
    let pinned = fx.tmp.path().join("pinned/claude").display().to_string();
    assert_eq!(chat, pinned);
    assert!(
        argv.contains(&format!("--claude-binary\n{pinned}\n")),
        "{argv}"
    );
    assert!(!argv.contains("--claude-unusable"), "{argv}");

    let (_fx, _, argv) = start(false).await;
    assert!(
        argv.contains("--claude-unusable\nClaude Code 2.1.200 "),
        "{argv}"
    );
}
