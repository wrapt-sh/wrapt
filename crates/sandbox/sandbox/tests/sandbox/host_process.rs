//! The process runner, the memory-backed volume and the toolchain bundle of the host runner
//! (OS4d plan Task 3 and amendments B1, B4, M2, M4, M7).
//!
//! Command construction is pure and tested as text. Real behaviour (Stop, observation, two
//! independent daemons) uses a fake `wrapt-threadd` shell script in a temp directory: no
//! agent, no model, no network. Tests that need tmux skip with a message when it is absent; the
//! two-daemon test needs the real `wrapt-threadd` binary and builds it when absent.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wrapt_sandbox::host::asuser::{
    AsUser, DirectUser, Invocation, Output, RecordingUser, sudo_wrap,
};
use wrapt_sandbox::host::policy::{FsTypeProbe, Refusal, build_env};
use wrapt_sandbox::host::process::{
    MAX_SOCKET_PATH, ProcEntry, ProcessRunner, PsScan, SandboxTag, ThreaddPaths, ThreaddPlan,
    launch_invocation, parse_ps_table, parse_tagged, reachable, scope_properties, scope_unit,
    threadd_args,
};
use wrapt_sandbox::host::volume::{
    DirVolume, RamVolume, RuntimeVolume, VolumeError, map_runtime_path,
};

fn short_tmp() -> tempfile::TempDir {
    // Unix socket paths are short on macOS: keep the root under /tmp.
    tempfile::Builder::new()
        .prefix("wp")
        .tempdir_in("/tmp")
        .unwrap()
}

/// The tag of `th-1` of the runner in `/r`.
fn tag_1() -> SandboxTag {
    SandboxTag::new(Path::new("/r"), "th-1")
}

fn plan(run: &Path, mem: &Path, systemd: bool) -> ThreaddPlan {
    ThreaddPlan {
        tag: tag_1(),
        threadd_binary: PathBuf::from("/opt/wp/bin/wrapt-threadd"),
        paths: ThreaddPaths::new(run, mem),
        mcp_port: 40123,
        driver_command:
            "node --disable-warning=ExperimentalWarning /opt/wp/tc/agent-driver/src/main.ts".into(),
        claude_binary: Some(PathBuf::from("/usr/local/bin/claude")),
        claude_unusable: None,
        codex_binary: None,
        claude_skills_dir: Some(PathBuf::from("/opt/wp/tc/skills/claude")),
        claude_plugins_dir: Some(PathBuf::from("/opt/wp/tc/plugins")),
        codex_skills_dir: Some(PathBuf::from("/opt/wp/tc/skills/codex")),
        env: build_env(
            [
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                (
                    "DOCKER_HOST".to_owned(),
                    "unix:///var/run/docker.sock".to_owned(),
                ),
                (
                    "WRAPT__DATABASE__URL".to_owned(),
                    "postgres://server-secret.example".to_owned(),
                ),
            ],
            Path::new("/home/agent"),
            tag_1().value(),
        ),
        limits: Some((4, 16384)),
        systemd,
        bus_env: Vec::new(),
        codex_auth_shared_dir: None,
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

// ---- command construction (pure) ----

#[test]
fn the_launch_command_has_a_cleared_environment_and_the_full_threadd_flag_set() {
    let p = plan(Path::new("/r/run/th-1"), Path::new("/mem/th-1"), false);
    let inv = launch_invocation(&p);
    assert_eq!(inv.program, "/opt/wp/bin/wrapt-threadd");
    assert_eq!(inv.args[0], "serve");
    assert!(inv.args.contains(&"--repositories-present".to_owned()));
    // LC1: terminals only (loopback is the person's computer), the thread's own agent home
    // prepared for the console, and a spool that leaves room on the 64 MiB memory volume.
    assert!(inv.args.contains(&"--pty-only".to_owned()));
    assert!(inv.args.contains(&"--seed-agent-home".to_owned()));
    assert_eq!(arg_after(&inv.args, "--recording-spool-mib"), Some("16"));
    for (flag, want) in [
        ("--run-dir", "/mem/th-1/threadd"),
        ("--workdir", "/r/run/th-1/workspace"),
        ("--data-root", "/r/run/th-1"),
        ("--cert-dir", "/mem/th-1/tunnel"),
        ("--tmux-socket", "/mem/th-1/tmux.sock"),
        ("--credentials-file", "/mem/th-1/agent-credentials.env"),
        ("--codex-auth-path", "/mem/th-1/codex-auth/auth.json"),
        ("--environment-base-file", "/mem/th-1/environment.base"),
        ("--agent-env-file", "/mem/th-1/agent.env"),
        ("--tunnel-config", "/mem/th-1/threadd.json"),
        ("--thread-json", "/mem/th-1/thread.json"),
        ("--mcp-listen", "127.0.0.1:40123"),
        ("--claude-binary", "/usr/local/bin/claude"),
        ("--claude-skills-dir", "/opt/wp/tc/skills/claude"),
        ("--claude-plugins-dir", "/opt/wp/tc/plugins"),
        ("--codex-skills-dir", "/opt/wp/tc/skills/codex"),
        ("--threadd-binary", "/opt/wp/bin/wrapt-threadd"),
    ] {
        assert_eq!(arg_after(&inv.args, flag), Some(want), "{flag}");
    }
    assert!(
        arg_after(&inv.args, "--driver-command").is_some_and(|c| c.starts_with("node ")),
        "the driver comes from the toolchain"
    );
    // An absent binary is not passed (threadd keeps its default and reports it missing).
    assert!(!inv.args.contains(&"--codex-binary".to_owned()));
    // The environment is exactly the allow list; nothing of the server leaks.
    let keys: Vec<&str> = inv.env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["PATH", "HOME", "WRAPT_SANDBOX_ID"]);
    assert!(
        inv.env
            .contains(&("WRAPT_SANDBOX_ID".into(), tag_1().value().into()))
    );
    assert!(!format!("{inv:?}").contains("server-secret"));
    assert!(!format!("{inv:?}").contains("DOCKER_HOST"));
    // tmux runs as the daemon's own user: no setpriv switch is requested.
    assert!(!inv.args.contains(&"--tmux-user".to_owned()));
}

/// ADR-0054 (2026-12-09): the shared Codex login directory goes to threadd when the plan has
/// one, and nothing is passed otherwise (a VM's threadd never gets the flag).
#[test]
fn the_shared_codex_login_directory_is_passed_only_when_planned() {
    let mut p = plan(Path::new("/r/run/th-1"), Path::new("/mem/th-1"), false);
    assert!(!threadd_args(&p).contains(&"--codex-auth-shared-dir".to_owned()));
    p.codex_auth_shared_dir = Some(PathBuf::from("/mem/codex.logins"));
    assert_eq!(
        arg_after(&threadd_args(&p), "--codex-auth-shared-dir"),
        Some("/mem/codex.logins")
    );
}

#[test]
fn every_credential_and_runtime_path_lies_under_the_memory_volume() {
    let paths = ThreaddPaths::new(Path::new("/r/run/th-1"), Path::new("/mem/th-1"));
    for p in paths.memory_backed() {
        assert!(
            p.starts_with("/mem/th-1"),
            "{} is outside the memory volume",
            p.display()
        );
    }
    for p in paths.workspace_side() {
        assert!(
            p.starts_with("/r/run/th-1"),
            "{} is outside the run directory",
            p.display()
        );
    }
    // And together they are everything handed to threadd: no path outside both.
    let inv = launch_invocation(&plan(
        Path::new("/r/run/th-1"),
        Path::new("/mem/th-1"),
        false,
    ));
    for flag in [
        "--run-dir",
        "--workdir",
        "--data-root",
        "--cert-dir",
        "--tmux-socket",
        "--credentials-file",
        "--codex-auth-path",
        "--environment-base-file",
        "--agent-env-file",
        "--tunnel-config",
        "--thread-json",
    ] {
        let v = Path::new(arg_after(&inv.args, flag).unwrap());
        assert!(
            v.starts_with("/mem/th-1") || v.starts_with("/r/run/th-1"),
            "{flag} = {}",
            v.display()
        );
    }
}

#[test]
fn on_linux_the_scope_carries_the_memory_and_cpu_limits_of_the_size() {
    let inv = launch_invocation(&plan(
        Path::new("/r/run/th-1"),
        Path::new("/mem/th-1"),
        true,
    ));
    assert_eq!(inv.program, "systemd-run");
    assert_eq!(&inv.args[..2], ["--user", "--scope"]);
    // The unit names the runner: two Wrapts of one account both have a `th-1`.
    let unit = scope_unit(&tag_1());
    assert!(inv.args.contains(&format!("--unit={unit}")));
    assert!(unit.starts_with("wrapt-host-") && unit.ends_with("-th-1"));
    assert_ne!(
        unit,
        scope_unit(&SandboxTag::new(Path::new("/other"), "th-1"))
    );
    assert_eq!(arg_after(&inv.args, "-p"), Some("MemoryMax=16384M"));
    assert!(inv.args.windows(2).any(|w| w == ["-p", "CPUQuota=400%"]));
    let sep = inv.args.iter().position(|a| a == "--").unwrap();
    // `env -i` re-clears the scope's environment to the plan's own.
    assert_eq!(&inv.args[sep + 1..sep + 3], ["env", "-i"]);
    let daemon = inv
        .args
        .iter()
        .position(|a| a == "/opt/wp/bin/wrapt-threadd")
        .unwrap();
    assert_eq!(inv.args[daemon + 1], "serve");
    assert!(inv.args[sep + 3..daemon].contains(&format!("WRAPT_SANDBOX_ID={}", tag_1().value())));
    assert_eq!(
        scope_properties(2, 8192),
        ["-p", "MemoryMax=8192M", "-p", "CPUQuota=200%"]
    );
    // Without systemd (macOS) the daemon is started directly and the limits are advisory.
    let direct = launch_invocation(&plan(
        Path::new("/r/run/th-1"),
        Path::new("/mem/th-1"),
        false,
    ));
    assert_eq!(direct.program, "/opt/wp/bin/wrapt-threadd");
}

#[test]
fn an_agent_user_wraps_the_launch_in_sudo_with_a_separate_user_argument() {
    let inv = launch_invocation(&plan(
        Path::new("/r/run/th-1"),
        Path::new("/mem/th-1"),
        false,
    ));
    let wrapped = sudo_wrap("agent", &inv);
    assert_eq!(wrapped.program, "sudo");
    assert_eq!(&wrapped.args[..6], ["-n", "-u", "agent", "--", "env", "-i"]);
    assert!(
        wrapped
            .args
            .contains(&format!("WRAPT_SANDBOX_ID={}", tag_1().value()))
    );
    assert!(!wrapped.args.iter().any(|a| a.contains("DOCKER_HOST")));
    assert!(
        wrapped.env.is_empty(),
        "sudo's own environment is not the agent's"
    );
}

#[test]
fn a_socket_path_that_cannot_fit_is_refused() {
    let long = format!("/tmp/{}", "x".repeat(MAX_SOCKET_PATH));
    let paths = ThreaddPaths::new(Path::new("/r/run/th-1"), Path::new(&long));
    assert!(
        paths
            .check_socket_lengths()
            .unwrap_err()
            .contains("too long")
    );
    assert!(
        ThreaddPaths::new(Path::new("/r/run/th-1"), Path::new("/mem/th-1"))
            .check_socket_lengths()
            .is_ok()
    );
}

#[test]
fn the_free_port_is_a_real_loopback_port_and_differs_between_calls_in_use() {
    let a = wrapt_sandbox::host::process::free_port().unwrap();
    let held = std::net::TcpListener::bind(("127.0.0.1", a)).unwrap();
    let b = wrapt_sandbox::host::process::free_port().unwrap();
    assert_ne!(a, b);
    drop(held);
}

// ---- the process table (pure) ----

fn row(pid: u32, ppid: u32, pgid: u32, sid: Option<u32>) -> ProcEntry {
    ProcEntry {
        pid,
        ppid,
        pgid,
        sid,
        zombie: false,
        tagged: false,
        start: String::new(),
    }
}

#[test]
fn ps_output_is_parsed_with_and_without_a_session_column() {
    let linux = "  100     1   100   100 Ss    Mon Nov 23 10:00:01 2026\n  101   100   100   100 S+    Mon Nov 23 10:00:02 2026\n  102   100   100   100 Z\nbad line\n";
    let t = parse_ps_table(linux, true);
    assert_eq!(t.len(), 3);
    assert_eq!(
        (t[1].pid, t[1].ppid, t[1].pgid, t[1].sid),
        (101, 100, 100, Some(100))
    );
    assert!(t[2].zombie && !t[0].zombie);
    assert_eq!(t[0].start, "Mon Nov 23 10:00:01 2026");
    let mac = "  100     1   100 Ss    Mon Nov 23 10:00:01 2026\n  101   100   100 S\n";
    let t = parse_ps_table(mac, false);
    assert_eq!(t.len(), 2);
    assert_eq!(t[0].sid, None);
}

#[test]
fn the_sandbox_tag_is_matched_as_a_whole_word_and_only_for_its_runner() {
    let tag = tag_1();
    let mine = tag.value();
    let other = SandboxTag::new(Path::new("/other"), "th-1");
    assert_ne!(mine, other.value());
    let env = format!(
        "  200 sleep 5 PATH=/bin WRAPT_SANDBOX_ID={mine} HOME=/h
  201 sleep 5 WRAPT_SANDBOX_ID={mine}0
  202 sleep 5 XWRAPT_SANDBOX_ID={mine}
  203 sleep 5 WRAPT_SANDBOX_ID={}
  204 claude WRAPT_SANDBOX_ID=th-1 HOME=/r/run/th-1/home
  205 claude WRAPT_SANDBOX_ID=th-1 HOME=/other/run/th-1/home
  206 claude WRAPT_SANDBOX_ID=th-1 HOME=/r2/run/th-1/home
  207 claude WRAPT_SANDBOX_ID=th-10 HOME=/r/run/th-10/home
  208 claude WRAPT_SANDBOX_ID=th-1 PATH=/r/toolchain/bin:/bin HOME=/other/run/th-1/home
  209 wrapt-threadd serve --data-root /r/run/th-1 --mcp-listen 127.0.0.1:1 WRAPT_SANDBOX_ID=th-1
  210 wrapt-threadd serve --data-root /other/run/th-1 --driver-command /r/toolchain/driver WRAPT_SANDBOX_ID=th-1
",
        other.value()
    );
    let mut tagged: Vec<u32> = parse_tagged(&env, &tag).into_iter().collect();
    tagged.sort_unstable();
    // 204 and 209 were started before the tag named the runner, in this runner's directory. 208
    // and 210 are another runner's that uses the toolchain of this one.
    assert_eq!(tagged, [200, 204, 209]);
    let spaced = SandboxTag::new(Path::new("/Application Support/r"), "th-1");
    let line = "211 claude WRAPT_SANDBOX_ID=th-1 HOME=/Application Support/r/run/th-1/home A=b";
    assert!(parse_tagged(line, &spaced).contains(&211));
}

/// Not a test of its own: prints the tag for a relative root, seen from its working directory.
#[test]
#[allow(clippy::print_stdout)] // the other test reads it
fn prints_the_tag_of_a_relative_root_when_another_test_starts_it() {
    println!(
        "tag={}",
        SandboxTag::new(Path::new("var/host"), "th-1").value()
    );
}

#[test]
fn the_same_relative_root_in_two_working_directories_is_two_runners() {
    let (a, b) = (short_tmp(), short_tmp());
    let tag_seen_from = |dir: &Path| {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--nocapture",
                "host_process::prints_the_tag_of_a_relative_root_when_another_test_starts_it",
            ])
            .current_dir(dir)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let (_, rest) = text.split_once("tag=").expect(&text);
        rest.split_whitespace().next().unwrap().to_owned()
    };
    let seen = tag_seen_from(a.path());
    assert_ne!(seen, tag_seen_from(b.path()));
    // The directory counts, not how it is written, and not whether it exists yet.
    let written_out = SandboxTag::new(&a.path().join("var/host"), "th-1");
    assert_eq!(seen, written_out.value());
    std::fs::create_dir_all(a.path().join("var/host")).unwrap();
    assert_eq!(seen, tag_seen_from(a.path()));
}

#[test]
fn reachable_follows_the_tag_the_group_the_session_and_the_parent_chain() {
    let me = std::process::id();
    let mut table = vec![
        row(1, 0, 1, Some(1)),
        row(100, 1, 100, Some(100)),   // the daemon: a root
        row(101, 100, 100, Some(100)), // its child, same group
        row(102, 101, 102, Some(100)), // a child that left the group, same session
        row(103, 102, 103, Some(103)), // a grandchild that left both: found by the parent chain
        row(200, 1, 200, Some(200)),   // unrelated
        row(300, 1, 300, Some(300)),   // reparented, scrubbed, but in a root's session below
        row(301, 1, 301, Some(777)),   // tagged, otherwise unreachable
        row(500, 1, 500, Some(500)),   // tmux server (a root)
        row(501, 500, 501, Some(501)), // a pane
        row(502, 1, 502, Some(501)),   // a workload reparented to init but in the pane's session
    ];
    table[8].tagged = false;
    table[7].tagged = true;
    table[6].sid = Some(100);
    let mut zombie = row(104, 100, 100, Some(100));
    zombie.zombie = true;
    table.push(zombie);
    table.push(row(me, 100, 100, Some(100)));
    let got = reachable(&table, &[100, 500, 501]);
    assert_eq!(got, [100, 101, 102, 103, 300, 301, 500, 501, 502]);
    assert!(!got.contains(&1) && !got.contains(&200) && !got.contains(&104) && !got.contains(&me));
}

// ---- runtime volume ----

struct Fs(&'static str);
impl FsTypeProbe for Fs {
    fn fs_type(&self, _: &Path) -> Option<String> {
        Some(self.0.to_owned())
    }
}

#[test]
fn a_disk_backed_runtime_directory_is_never_used_and_there_is_no_fallback() {
    let tmp = short_tmp();
    let vol = DirVolume::new(
        Arc::new(DirectUser),
        vec![tmp.path().join("mem")],
        Arc::new(Fs("ext4")),
        &tmp.path().join("state"),
    );
    match vol.mount("th-1") {
        Err(VolumeError::Refused(Refusal::NoMemoryBackedRuntimeDir)) => {}
        other => panic!("expected refusal, got {other:?}"),
    }
    assert!(vol.check().is_err());
    assert!(
        !tmp.path().join("mem").exists(),
        "nothing was created on the disk-backed path"
    );
    let none = DirVolume::new(
        Arc::new(DirectUser),
        vec![],
        Arc::new(Fs("tmpfs")),
        &tmp.path().join("state"),
    );
    assert!(matches!(
        none.mount("th-1"),
        Err(VolumeError::Refused(Refusal::NoMemoryBackedRuntimeDir))
    ));
}

#[test]
fn a_verified_memory_directory_is_private_and_removed_on_unmount() {
    let tmp = short_tmp();
    std::fs::create_dir(tmp.path().join("mem")).unwrap();
    let vol = DirVolume::new(
        Arc::new(DirectUser),
        vec![tmp.path().join("mem")],
        Arc::new(Fs("tmpfs")),
        &tmp.path().join("state"),
    );
    assert!(vol.existing("th-1").is_none());
    let dir = vol.mount("th-1").unwrap();
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(vol.existing("th-1"), Some(dir.clone()));
    std::fs::write(dir.join("secret"), "x").unwrap();
    vol.unmount("th-1").unwrap();
    assert!(!dir.exists());
    vol.unmount("th-1").unwrap();
}

#[test]
fn runtime_paths_map_under_the_memory_directory_only() {
    let mem = Path::new("/mem/th-1");
    assert_eq!(
        map_runtime_path(mem, "/run/wrapt/codex-auth/auth.json"),
        Some(PathBuf::from("/mem/th-1/codex-auth/auth.json"))
    );
    assert_eq!(map_runtime_path(mem, "/etc/passwd"), None);
}

#[test]
fn the_macos_ram_volume_commands_are_built_and_parsed_correctly() {
    let attach = RamVolume::attach_command(64);
    assert_eq!(
        (attach.program.as_str(), attach.args.as_slice()),
        (
            "/usr/bin/hdiutil",
            ["attach", "-nomount", "ram://131072"]
                .map(String::from)
                .as_slice()
        )
    );
    let line = |inv: Invocation| format!("{} {}", inv.program, inv.args.join(" "));
    assert_eq!(
        line(RamVolume::private_device_command("/dev/disk9")),
        "/bin/chmod 600 /dev/disk9 /dev/rdisk9"
    );
    assert_eq!(
        line(RamVolume::format_command(
            "wp-th-1",
            "/dev/disk9",
            "501",
            "20"
        )),
        "/sbin/newfs_hfs -U 501 -G 20 -M 700 -v wp-th-1 /dev/disk9"
    );
    assert_eq!(
        line(RamVolume::mount_command("/dev/disk9")),
        "/usr/sbin/diskutil mount -mountOptions owners /dev/disk9"
    );
    assert_eq!(
        line(RamVolume::release_command("/dev/disk9")),
        "/usr/bin/hdiutil detach /dev/disk9"
    );
    assert_eq!(
        RamVolume::detach_command("/dev/disk9").args,
        ["detach", "/dev/disk9", "-force"]
    );
    assert_eq!(
        RamVolume::parse_device("/dev/disk9          \n").as_deref(),
        Some("/dev/disk9")
    );
    assert_eq!(RamVolume::parse_device("/dev/disk9s1 x"), None);
    assert_eq!(RamVolume::parse_device("garbage"), None);
    assert_eq!(
        RamVolume::mount_point("wp-th-1-0a1b2c3d4e"),
        PathBuf::from("/Volumes/wp-th-1-0a1b2c3d4e")
    );
    assert_eq!(RamVolume::label("th-1", "0a1b2c3d4e"), "wp-th-1-0a1b2c3d4e");
    let table = RamVolume::mount_table_command();
    assert_eq!(
        (table.program.as_str(), table.args.len()),
        ("/sbin/mount", 0)
    );
}

/// The mount table as `/sbin/mount` prints it; mount points may contain spaces, and a device
/// name is matched whole (`/dev/disk1` is not `/dev/disk15`).
#[test]
fn the_mount_point_of_a_device_is_read_from_the_mount_table() {
    let table = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
                 devfs on /dev (devfs, local, nobrowse)\n\
                 /dev/disk15 on /Volumes/wp-th-1 (hfs, local, nodev, nosuid, noowners, mounted by maya)\n\
                 /dev/disk19 on /Volumes/wp-th-1 1 (hfs, local, nodev, nosuid, noowners, mounted by maya)\n";
    assert_eq!(
        RamVolume::parse_mount_point(table, "/dev/disk15"),
        Some(PathBuf::from("/Volumes/wp-th-1"))
    );
    assert_eq!(
        RamVolume::parse_mount_point(table, "/dev/disk19"),
        Some(PathBuf::from("/Volumes/wp-th-1 1"))
    );
    assert_eq!(RamVolume::parse_mount_point(table, "/dev/disk1"), None);
    assert_eq!(RamVolume::parse_mount_point(table, "/dev/disk3"), None);
    assert_eq!(RamVolume::parse_mount_point("", "/dev/disk15"), None);
}

#[test]
fn the_ram_volume_creates_and_detaches_through_the_injected_runner() {
    let tmp = short_tmp();
    // The label `newfs_hfs` was asked for, and so where the device was mounted.
    let label = Arc::new(std::sync::Mutex::new(String::new()));
    let seen = label.clone();
    let exec = Arc::new(RecordingUser::with_responder(
        None,
        move |inv: &Invocation| {
            let stdout = match (inv.program.as_str(), inv.args.first().map(String::as_str)) {
                ("/usr/bin/hdiutil", Some("attach")) => "/dev/disk9  \n".to_owned(),
                ("/sbin/newfs_hfs", _) => {
                    *seen.lock().unwrap() = inv.args[7].clone();
                    String::new()
                }
                ("/usr/bin/id", Some("-u")) => "501\n".to_owned(),
                ("/usr/bin/id", Some("-g")) => "20\n".to_owned(),
                ("/sbin/mount", None) => {
                    let label = seen.lock().unwrap();
                    if label.is_empty() {
                        String::new()
                    } else {
                        format!("/dev/disk9 on /Volumes/{label} (hfs, local, nodev, nosuid)\n")
                    }
                }
                _ => String::new(),
            };
            Output {
                stdout,
                ..Output::default()
            }
        },
    ));
    let vol = RamVolume::new(exec.clone(), tmp.path(), 64).with_device_probe(|_| Ok(()));
    let point = vol.mount("th-1").unwrap();
    let label = label.lock().unwrap().clone();
    assert!(label.starts_with("wp-th-1-"), "{label}");
    assert_eq!(point, PathBuf::from("/Volumes").join(&label));
    let calls: Vec<String> = exec
        .invocations()
        .iter()
        .map(|i| format!("{} {}", i.program, i.args.join(" ")))
        .collect();
    assert_eq!(
        calls,
        [
            "/usr/bin/hdiutil attach -nomount ram://131072",
            "/bin/chmod 600 /dev/disk9 /dev/rdisk9",
            "/usr/bin/id -u",
            "/usr/bin/id -g",
            &format!("/sbin/newfs_hfs -U 501 -G 20 -M 700 -v {label} /dev/disk9"),
            "/usr/sbin/diskutil mount -mountOptions owners /dev/disk9",
            "/sbin/mount ",
        ]
    );
    vol.unmount("th-1").unwrap();
    let last = exec.invocations().pop().unwrap();
    assert_eq!(
        (last.program.as_str(), last.args.join(" ")),
        ("/usr/bin/hdiutil", "detach /dev/disk9 -force".to_owned())
    );
    // A failed mount detaches the device again and reports the error.
    let failing = Arc::new(RecordingUser::with_responder(None, |inv: &Invocation| {
        if inv.program == "/usr/sbin/diskutil" {
            Output {
                status: 1,
                stderr: "no".into(),
                ..Output::default()
            }
        } else {
            Output {
                stdout: "/dev/disk8\n".into(),
                ..Output::default()
            }
        }
    }));
    let vol = RamVolume::new(failing.clone(), tmp.path(), 64).with_device_probe(|_| Ok(()));
    assert!(matches!(vol.mount("th-2"), Err(VolumeError::Failed(_))));
    assert_eq!(
        failing.invocations().last().unwrap().args,
        ["detach", "/dev/disk8", "-force"]
    );
}

/// The commands of the RAM volume.
fn ram_volume_commands() -> [Invocation; 6] {
    [
        RamVolume::attach_command(64),
        RamVolume::private_device_command("/dev/disk9"),
        RamVolume::format_command("wp-th-1-0a1b2c3d4e", "/dev/disk9", "501", "20"),
        RamVolume::mount_command("/dev/disk9"),
        RamVolume::detach_command("/dev/disk9"),
        RamVolume::mount_table_command(),
    ]
}

/// Every command runs with a cleared environment (`asuser`), where a bare name is looked up
/// only in the default `/usr/bin:/bin`. `diskutil` lives in `/usr/sbin`, so a bare name could
/// never start it and no macOS thread could start.
#[test]
fn the_ram_volume_names_its_tools_by_absolute_path() {
    for inv in ram_volume_commands() {
        assert!(
            Path::new(&inv.program).is_absolute(),
            "{} is not an absolute path",
            inv.program
        );
    }
}

/// On a Mac each tool starts the way the runner starts it: with no environment at all. Without
/// arguments each one only prints its usage.
#[cfg(target_os = "macos")]
#[test]
fn the_ram_volume_tools_start_with_a_cleared_environment_on_macos() {
    for inv in ram_volume_commands() {
        let started = DirectUser.run(&Invocation::new(&inv.program, &[]));
        assert!(
            started.is_ok(),
            "{} could not start: {:?}",
            inv.program,
            started.err()
        );
    }
}

// ---- real processes ----

fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A fake `wrapt-threadd`: parses the flags it needs, optionally starts a tmux pane with a
/// scrubbed background workload and a background child of its own, then stays alive. `$1` of
/// `relay` echoes stdin.
fn fake_threadd(dir: &Path, tag: &str, with_tmux: bool) -> PathBuf {
    fake_threadd_with(dir, tag, with_tmux, false)
}

/// `scrub_tmux`: the tmux server itself starts with an empty environment, so it carries no tag
/// and, once it daemonizes, no parent chain either: only tmux's own answers find it.
fn fake_threadd_with(dir: &Path, tag: &str, with_tmux: bool, scrub_tmux: bool) -> PathBuf {
    let script = dir.join(format!("fake-threadd-{tag}"));
    let prefix = if scrub_tmux {
        "env -i PATH=\"$PATH\" "
    } else {
        ""
    };
    let tmux = if with_tmux {
        format!(
            "{prefix}tmux -S \"$SOCK\" -f /dev/null new-session -d \"sh -c 'env -i /bin/sleep {tag}1 & exec /bin/sleep {tag}2'\"\n"
        )
    } else {
        String::new()
    };
    write_script(
        &script,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = relay ]; then exec cat; fi\nwhile [ $# -gt 0 ]; do case \"$1\" in --tmux-socket) SOCK=$2; shift;; --run-dir) RUN=$2; shift;; esac; shift; done\nmkdir -p \"$RUN\"; : > \"$RUN/threadd.sock\"\n{tmux}env -i /bin/sleep {tag}3 &\n/bin/sleep {tag}4 &\nexec /bin/sleep {tag}5\n"
        ),
    );
    script
}

fn running_commands() -> Vec<(u32, String)> {
    let out = std::process::Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let (pid, cmd) = l.split_once(' ')?;
            Some((pid.parse().ok()?, cmd.trim().to_owned()))
        })
        .collect()
}

fn count_sleeping(tag: &str) -> usize {
    running_commands()
        .iter()
        .filter(|(_, c)| (1..=5).any(|n| c.ends_with(&format!("sleep {tag}{n}"))))
        .count()
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn runner(state: &Path) -> ProcessRunner {
    let exec: Arc<dyn AsUser> = Arc::new(DirectUser);
    ProcessRunner::new(exec.clone(), Arc::new(PsScan::new(exec)), state)
        .with_grace(Duration::from_millis(500))
        .with_path(&std::env::var("PATH").unwrap())
}

fn fake_plan(tmp: &Path, sandbox: &str, script: &Path) -> (ThreaddPlan, ThreaddPaths) {
    let run = tmp.join("run").join(sandbox);
    let mem = tmp.join("mem").join(sandbox);
    std::fs::create_dir_all(&run).unwrap();
    std::fs::create_dir_all(&mem).unwrap();
    let mut p = plan(&run, &mem, false);
    p.tag = SandboxTag::new(tmp, sandbox);
    p.threadd_binary = script.to_path_buf();
    p.env = build_env(
        [("PATH".to_owned(), std::env::var("PATH").unwrap())],
        tmp,
        p.tag.value(),
    );
    let paths = p.paths.clone();
    (p, paths)
}

fn tmux_present() -> bool {
    std::process::Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn stop_kills_a_real_tmux_pane_its_scrubbed_workload_and_everything_tagged() {
    if !tmux_present() {
        eprintln!("skipped: tmux is not installed");
        return;
    }
    let tmp = short_tmp();
    let script = fake_threadd(tmp.path(), "7101", true);
    let (p, paths) = fake_plan(tmp.path(), "th-stop", &script);
    let r = runner(tmp.path());
    let pid = r.start("th-stop", &launch_invocation(&p), None).unwrap();
    assert_eq!(r.recorded_pid("th-stop"), Some(pid));
    wait_for("the workloads", || {
        count_sleeping("7101") == 5 && paths.tmux_socket.exists()
    });
    let seen = r.observe_one("th-stop").unwrap();
    assert!(seen.alive && seen.leader == Some(pid));
    let stopped = r.stop("th-stop", &paths.tmux_socket, None).unwrap();
    assert!(stopped.contains(&pid));
    wait_for("every process to be gone", || count_sleeping("7101") == 0);
    assert_eq!(r.recorded_pid("th-stop"), None, "the pidfile is removed");
    // Stop is idempotent.
    r.stop("th-stop", &paths.tmux_socket, None).unwrap();
    let _ = std::process::Command::new("tmux")
        .args(["-S", &paths.tmux_socket.to_string_lossy(), "kill-server"])
        .output();
}

#[test]
fn stop_finds_a_detached_tmux_server_that_carries_no_tag_through_tmux_itself() {
    if !tmux_present() {
        eprintln!("skipped: tmux is not installed");
        return;
    }
    let tmp = short_tmp();
    let script = fake_threadd_with(tmp.path(), "7501", true, true);
    let (p, paths) = fake_plan(tmp.path(), "th-scrub", &script);
    let r = runner(tmp.path());
    r.start("th-scrub", &launch_invocation(&p), None).unwrap();
    wait_for("the workloads", || {
        count_sleeping("7501") == 5 && paths.tmux_socket.exists()
    });
    r.stop("th-scrub", &paths.tmux_socket, None).unwrap();
    wait_for("every process to be gone", || count_sleeping("7501") == 0);
}

/// Not a test of its own: the process of the next one. macOS hides the environment of Apple's
/// programs, `sleep` too, so the process must be a program of ours.
#[test]
fn waits_when_another_test_starts_it() {
    if std::env::var_os("WAIT_TO_BE_STOPPED").is_some() {
        std::thread::sleep(Duration::from_secs(30));
    }
}

#[test]
fn stop_leaves_the_same_sandbox_of_another_runner_alone() {
    let (ours, theirs) = (short_tmp(), short_tmp());
    let start = |root: &Path| {
        let r = runner(root);
        let inv = Invocation {
            program: std::env::current_exe().unwrap().display().to_string(),
            args: ["--exact", "host_process::waits_when_another_test_starts_it"]
                .map(str::to_owned)
                .to_vec(),
            env: vec![
                ("WAIT_TO_BE_STOPPED".to_owned(), "1".to_owned()),
                (
                    "WRAPT_SANDBOX_ID".to_owned(),
                    r.tag("th-1").value().to_owned(),
                ),
            ],
            stdin: None,
        };
        let pid = r.start("th-1", &inv, None).unwrap();
        (r, pid)
    };
    let (our_runner, our_pid) = start(ours.path());
    let (their_runner, their_pid) = start(theirs.path());
    let seen = our_runner.observe_one("th-1").unwrap();
    assert_eq!(seen.pids, [our_pid], "the other thread is not ours");
    let stopped = our_runner
        .stop("th-1", &ours.path().join("tmux.sock"), None)
        .unwrap();
    assert_eq!(stopped, [our_pid]);
    assert!(
        their_runner.observe_one("th-1").unwrap().alive,
        "stopping our TH-1 stopped the TH-1 of the other Wrapt"
    );
    let stopped = their_runner
        .stop("th-1", &theirs.path().join("tmux.sock"), None)
        .unwrap();
    assert_eq!(stopped, [their_pid]);
}

#[test]
fn stop_kills_a_background_child_that_scrubbed_its_environment() {
    let tmp = short_tmp();
    let script = fake_threadd(tmp.path(), "7201", false);
    let (p, paths) = fake_plan(tmp.path(), "th-grp", &script);
    let r = runner(tmp.path());
    r.start("th-grp", &launch_invocation(&p), None).unwrap();
    wait_for("the workloads", || count_sleeping("7201") == 3);
    r.stop("th-grp", &paths.tmux_socket, None).unwrap();
    wait_for("every process to be gone", || count_sleeping("7201") == 0);
}

/// The terminal recorder: tmux starts `sh -c "exec cat >> '<runtime dir>/…fifo'"`. Started
/// while the thread stops, it is nobody's child, macOS hides its environment, and it waits for
/// a reader that is gone. macOS cannot eject the volume then, and every later attach on that
/// Mac waits two minutes (2026-12-20).
#[test]
fn stop_ends_an_orphan_that_waits_on_a_pipe_of_the_runtime_directory() {
    let tmp = short_tmp();
    let blocked = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        let fifo = dir.join("rec.fifo");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.unwrap().success());
        let command = format!("exec cat >> '{}'", fifo.display());
        // The outer shell ends at once, which leaves the inner one without a parent.
        std::process::Command::new("sh")
            .args(["-c", "sh -c \"$1\" >/dev/null 2>&1 &", "sh", &command])
            .status()
            .unwrap();
        let waiting = move || {
            let all = running_commands();
            let found = all.iter().find(|(_, c)| c.ends_with(&command));
            found.map(|(pid, _)| *pid)
        };
        wait_for("the recorder", || waiting().is_some());
        waiting
    };
    let mem = tmp.path().join("mem/wp-th-1-0123456789");
    let ours = blocked(&mem);
    // Another Wrapt's thread of the same key, and a longer name.
    let other = blocked(&tmp.path().join("mem/wp-th-1-9876543210"));
    let longer = blocked(&tmp.path().join("mem/wp-th-1-0123456789x"));

    let r = runner(tmp.path());
    r.stop("th-1", &mem.join("tmux.sock"), None).unwrap();
    let left = (ours(), other(), longer());
    for pid in [left.0, left.1, left.2].into_iter().flatten() {
        let pid = pid.to_string();
        let _ = std::process::Command::new("kill").arg(pid).status();
    }
    assert_eq!(left.0, None, "the thread's own recorder ended");
    assert!(
        left.1.is_some() && left.2.is_some(),
        "others are left alone"
    );
}

#[test]
fn observation_reports_what_runs_and_never_kills() {
    let tmp = short_tmp();
    let script = fake_threadd(tmp.path(), "7301", false);
    let (p, paths) = fake_plan(tmp.path(), "th-obs", &script);
    let r = runner(tmp.path());
    assert!(r.observe().unwrap().is_empty());
    let pid = r.start("th-obs", &launch_invocation(&p), None).unwrap();
    wait_for("the workloads", || count_sleeping("7301") == 3);
    // A second runner over the same pid directory is a restarted control plane.
    let restarted = runner(tmp.path());
    let seen = restarted.observe().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        (seen[0].sandbox.as_str(), seen[0].leader, seen[0].alive),
        ("th-obs", Some(pid), true)
    );
    assert!(seen[0].pids.len() >= 3 && seen[0].pids.contains(&pid));
    // Observing twice changed nothing: it is still all running.
    restarted.observe().unwrap();
    assert_eq!(count_sleeping("7301"), 3);
    // The restarted runner can stop what the first one started.
    restarted.stop("th-obs", &paths.tmux_socket, None).unwrap();
    wait_for("every process to be gone", || count_sleeping("7301") == 0);
    let after = restarted.observe().unwrap();
    assert!(
        after.is_empty(),
        "the pidfile is gone with the process: {after:?}"
    );
}

#[test]
fn a_dead_daemon_is_reported_not_alive_and_a_recycled_pid_is_never_signalled() {
    let tmp = short_tmp();
    let r = runner(tmp.path());
    // An unrelated live process of ours, with another start time than the pidfile says.
    let mut other = std::process::Command::new("/bin/sleep")
        .arg("7401")
        .spawn()
        .unwrap();
    std::fs::create_dir_all(tmp.path().join("state/pids")).unwrap();
    std::fs::write(
        tmp.path().join("state/pids/th-old.pid"),
        format!("{}\tMon Jan  1 00:00:00 2001", other.id()),
    )
    .unwrap();
    let seen = r.observe_one("th-old").unwrap();
    assert!(
        !seen.alive,
        "a pid with another start time is not the daemon"
    );
    assert_eq!(seen.leader, Some(other.id()));
    r.stop("th-old", &tmp.path().join("none.sock"), None)
        .unwrap();
    assert!(
        other.try_wait().unwrap().is_none(),
        "the unrelated process was not signalled"
    );
    other.kill().unwrap();
    other.wait().unwrap();
}

// ---- two real wrapt-threadd processes ----

fn threadd_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let target = exe.parent()?.parent()?;
    let candidate = target.join("wrapt-threadd");
    if candidate.is_file() {
        return Some(candidate);
    }
    if std::env::var_os("WRAPT_SKIP_THREADD_BUILD").is_some() {
        return None;
    }
    let status = std::process::Command::new("cargo")
        .args(["build", "-p", "wrapt-threadd"])
        .env("CARGO_INCREMENTAL", "0")
        // Cargo-set package variables make `ring` rebuild (rerun-if-env-changed).
        .env_remove("CARGO_MANIFEST_DIR")
        .env_remove("CARGO_MANIFEST_PATH")
        .env_remove("CARGO_CRATE_NAME")
        .env_remove("CARGO_BIN_NAME")
        .env_remove("CARGO_PRIMARY_PACKAGE")
        .env_remove("OUT_DIR")
        .env_remove("CARGO_PKG_NAME")
        .env_remove("CARGO_PKG_VERSION")
        .env_remove("CARGO_PKG_VERSION_MAJOR")
        .env_remove("CARGO_PKG_VERSION_MINOR")
        .env_remove("CARGO_PKG_VERSION_PATCH")
        .env_remove("CARGO_PKG_VERSION_PRE")
        .env_remove("CARGO_PKG_AUTHORS")
        .env_remove("CARGO_PKG_DESCRIPTION")
        .env_remove("CARGO_PKG_HOMEPAGE")
        .env_remove("CARGO_PKG_REPOSITORY")
        .env_remove("CARGO_PKG_LICENSE")
        .env_remove("CARGO_PKG_LICENSE_FILE")
        .env_remove("CARGO_PKG_RUST_VERSION")
        .env_remove("CARGO_PKG_README")
        .status()
        .ok()?;
    (status.success() && candidate.is_file()).then_some(candidate)
}

fn tcp_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(300))
        .is_ok()
}

#[test]
fn two_real_threadd_processes_use_distinct_sockets_ports_and_paths_and_stop_independently() {
    let Some(binary) = threadd_binary() else {
        eprintln!("skipped: the wrapt-threadd binary is not built (cargo build -p wrapt-threadd)");
        return;
    };
    let tmp = short_tmp();
    let r = runner(tmp.path());
    let mut started = Vec::new();
    for sandbox in ["th-a", "th-b"] {
        let (mut p, paths) = fake_plan(tmp.path(), sandbox, &binary);
        // A fake driver command: threadd only starts it when a thread binding arrives, and none does.
        p.driver_command = "true".into();
        p.claude_binary = None;
        p.claude_skills_dir = None;
        p.claude_plugins_dir = None;
        p.codex_skills_dir = None;
        p.mcp_port = wrapt_sandbox::host::process::free_port().unwrap();
        // The port must be held by another sandbox's daemon, not just free now: bind order below.
        let pid = r
            .start(
                sandbox,
                &launch_invocation(&p),
                Some(&tmp.path().join(format!("{sandbox}.log"))),
            )
            .unwrap();
        let sock = paths.run_dir.join("threadd.sock");
        wait_for(&format!("{sandbox} sockets"), || {
            sock.exists() && tcp_open(p.mcp_port)
        });
        started.push((sandbox, pid, p, paths));
    }
    let (a, b) = (&started[0], &started[1]);
    assert_ne!(a.1, b.1);
    assert_ne!(a.2.mcp_port, b.2.mcp_port);
    assert_ne!(a.3.run_dir, b.3.run_dir);
    assert_ne!(a.3.tmux_socket, b.3.tmux_socket);
    assert!(a.3.run_dir.join("threadd.sock").exists() && b.3.run_dir.join("threadd.sock").exists());
    assert!(a.3.run_dir.join("control.sock").exists() && b.3.run_dir.join("control.sock").exists());
    // Stopping A leaves B running and listening.
    r.stop("th-a", &a.3.tmux_socket, None).unwrap();
    wait_for("A to be gone", || !tcp_open(a.2.mcp_port));
    assert!(tcp_open(b.2.mcp_port), "B must still be listening");
    assert!(r.observe_one("th-b").unwrap().alive);
    assert!(!r.observe_one("th-a").unwrap().alive);
    r.stop("th-b", &b.3.tmux_socket, None).unwrap();
    wait_for("B to be gone", || !tcp_open(b.2.mcp_port));
    // The arguments differ only by path and port.
    let (ia, ib) = (threadd_args(&a.2), threadd_args(&b.2));
    assert_ne!(
        arg_after(&ia, "--mcp-listen"),
        arg_after(&ib, "--mcp-listen")
    );
    assert_ne!(arg_after(&ia, "--run-dir"), arg_after(&ib, "--run-dir"));
}

#[test]
fn m3_systemd_for_another_account_is_detected_by_asking_as_that_account() {
    let bin = tempfile::tempdir().unwrap();
    std::fs::write(bin.path().join("systemd-run"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(
        bin.path().join("systemd-run"),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    let path = bin.path().to_string_lossy().into_owned();
    let exec = RecordingUser::new(Some("agent"));
    assert!(wrapt_sandbox::host::process::systemd_available_as(
        &exec,
        &path,
        Path::new("/run/user/4242")
    ));
    assert!(
        exec.invocations()
            .iter()
            .any(|i| i.program == "test" && i.args == ["-d", "/run/user/4242/systemd"]),
        "{:?}",
        exec.invocations()
    );
    // Without the binary there is no systemd to use.
    assert!(!wrapt_sandbox::host::process::systemd_available_as(
        &exec,
        "/nonexistent",
        Path::new("/run/user/4242")
    ));
}
