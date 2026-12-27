//! The seven prohibitions of ADR-0117 section 4 and the plan review's amendments, one
//! refusal test each (OS4d). Pure policy: no process, no network, temp dirs only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use wrapt_sandbox::host::config::HostConfig;
use wrapt_sandbox::host::policy::{
    BindingKind, DockerInThread, Environment, FsTypeProbe, PolicyContext, ProtectedPaths, Refusal,
    SocketProbe, build_env, check_agent_identity, check_container_sockets, check_enable_gate,
    check_loop, check_owner, check_paths, check_ready, count_login_accounts, default_socket_paths,
    docker_in_thread, evaluate, fs_type_from_mounts, pick_runtime_dir, runs_as,
    verify_memory_backed,
};

fn cfg() -> HostConfig {
    HostConfig {
        enabled: true,
        acknowledge_server_user: true,
        ..HostConfig::default()
    }
}

fn ctx() -> PolicyContext {
    PolicyContext {
        owner_handle: "ana".into(),
        binding_owner_handle: None,
        kind: BindingKind::Interactive,
        instance_members: Some(1),
        effective_uid: 501,
        agent_uid: None,
    }
}

struct Never;
impl SocketProbe for Never {
    fn accessible(&self, _: &Path) -> bool {
        false
    }
}

struct Open(Vec<PathBuf>);
impl SocketProbe for Open {
    fn accessible(&self, s: &Path) -> bool {
        self.0.iter().any(|p| p == s)
    }
}

struct Fs(&'static str);
impl FsTypeProbe for Fs {
    fn fs_type(&self, _: &Path) -> Option<String> {
        Some(self.0.to_owned())
    }
}

// ---- config ----

#[test]
fn config_defaults_are_all_off() {
    let c = HostConfig::default();
    assert!(!c.enabled && !c.allow_loops && !c.allow_host_daemon && !c.acknowledge_server_user);
    assert!(c.allowed_users.is_empty() && c.agent_user().is_none());
    assert_eq!(HostConfig::parse("").unwrap(), c);
    assert_eq!(HostConfig::parse("[runners]\n").unwrap(), c);
}

#[test]
fn config_parses_the_table_and_ignores_the_rest_of_the_file() {
    let text = r#"
        [server]
        port = 1
        [runners.other]
        x = 1
        [runners.host]
        enabled = true
        allowed_users = ["ana"]
        allow_loops = true
        agent_user = "wp-agent"
        allow_host_daemon = true
        acknowledge_server_user = true
        root = "/srv/runner-host"
        toolchain_dir = "/srv/toolchain"
    "#;
    let c = HostConfig::parse(text).unwrap();
    assert!(c.enabled && c.allow_loops && c.allow_host_daemon && c.acknowledge_server_user);
    assert_eq!(c.agent_user(), Some("wp-agent"));
    assert!(c.allows_user("ANA") && !c.allows_user("bo"));
    assert_eq!(c.root, Some(PathBuf::from("/srv/runner-host")));
    assert_eq!(c.toolchain_dir, Some(PathBuf::from("/srv/toolchain")));
}

#[test]
fn config_rejects_unknown_keys() {
    assert!(HostConfig::parse("[runners.host]\nenabled = true\nbogus = 1\n").is_err());
}

#[test]
fn config_load_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        HostConfig::load(&dir.path().join("absent.toml")),
        HostConfig::default()
    );
    let bad = dir.path().join("bad.toml");
    std::fs::write(&bad, "[runners.host]\nenabled = [").unwrap();
    assert_eq!(HostConfig::load(&bad), HostConfig::default());
    let unknown = dir.path().join("unknown.toml");
    std::fs::write(&unknown, "[runners.host]\nenabled = true\nnope = 1\n").unwrap();
    assert!(!HostConfig::load(&unknown).enabled);
    let none = dir.path().join("none.toml");
    std::fs::write(&none, "[server]\nport = 1\n").unwrap();
    assert!(!HostConfig::load(&none).enabled);
    let ok = dir.path().join("ok.toml");
    std::fs::write(&ok, "[runners.host]\nenabled = true\n").unwrap();
    assert!(HostConfig::load(&ok).enabled);
}

// ---- 1: shared server ----

#[test]
fn p1_disabled_refuses() {
    let c = HostConfig::default();
    assert_eq!(check_enable_gate(&c, &ctx()), Err(Refusal::NotEnabled));
}

#[test]
fn p1_two_members_and_owner_not_listed_refuses() {
    let mut x = ctx();
    x.instance_members = Some(2);
    let err = check_enable_gate(&cfg(), &x).unwrap_err();
    assert_eq!(
        err,
        Refusal::SharedServer {
            owner: "ana".into()
        }
    );
    assert_eq!(err.code(), "shared_server");
    // Listed owners pass.
    let mut c = cfg();
    c.allowed_users = vec!["Ana".into()];
    assert_eq!(check_enable_gate(&c, &x), Ok(()));
}

#[test]
fn p1_unknown_member_count_refuses() {
    let mut x = ctx();
    x.instance_members = None;
    assert_eq!(check_enable_gate(&cfg(), &x), Err(Refusal::MembersUnknown));
}

#[test]
fn p1_uid_zero_refuses() {
    let mut x = ctx();
    x.effective_uid = 0;
    assert_eq!(
        check_enable_gate(&cfg(), &x),
        Err(Refusal::ControlPlaneIsRoot)
    );
}

#[test]
fn p1_single_member_enabled_passes() {
    assert_eq!(check_enable_gate(&cfg(), &ctx()), Ok(()));
}

// ---- 2: the server's own user, unsaid ----

#[test]
fn p2_root_agent_user_refuses_by_name_and_by_uid() {
    let mut c = cfg();
    c.agent_user = Some("root".into());
    assert_eq!(
        check_agent_identity(&c, &ctx(), None),
        Err(Refusal::AgentUserIsRoot)
    );
    c.agent_user = Some("wp-agent".into());
    let mut x = ctx();
    x.agent_uid = Some(0);
    assert_eq!(
        check_agent_identity(&c, &x, None),
        Err(Refusal::AgentUserIsRoot)
    );
    x.agent_uid = Some(1001);
    assert_eq!(check_agent_identity(&c, &x, Some(5)), Ok(()));
}

#[test]
fn p2_multi_account_linux_without_agent_user_refuses() {
    let err = check_agent_identity(&cfg(), &ctx(), Some(2)).unwrap_err();
    assert_eq!(err, Refusal::MultiAccountWithoutAgentUser { accounts: 2 });
    assert_eq!(check_agent_identity(&cfg(), &ctx(), Some(1)), Ok(()));
    assert_eq!(check_agent_identity(&cfg(), &ctx(), None), Ok(()));
}

#[test]
fn login_accounts_are_counted_from_passwd_text() {
    let passwd = "root:x:0:0::/root:/bin/bash\ndaemon:x:1:1::/:/usr/sbin/nologin\n\
                  ana:x:1000:1000::/home/ana:/bin/bash\nbo:x:1001:1001::/home/bo:/bin/zsh\n\
                  svc:x:1002:1002::/var/svc:/usr/sbin/nologin\nf:x:1003:1003::/f:/bin/false\n\
                  # c:x:1004:1004::/c:/bin/sh\nnobody:x:65534:65534::/:/bin/sh\n";
    assert_eq!(count_login_accounts(passwd), 3); // ana, bo, nobody (uid >= 1000 with a shell)
}

#[test]
fn p2_server_user_unacknowledged_refuses_and_runs_as_says_so() {
    let mut c = cfg();
    c.acknowledge_server_user = false;
    let err = check_agent_identity(&c, &ctx(), None).unwrap_err();
    assert_eq!(err.code(), "server_user_unacknowledged");
    assert_eq!(runs_as(&c), "server-user");
    c.agent_user = Some("wp-agent".into());
    // An agent user whose uid is unknown is refused (B1); a resolved ordinary one passes.
    assert_eq!(
        check_agent_identity(&c, &ctx(), None).unwrap_err().code(),
        "agent_user_unresolved"
    );
    let mut x = ctx();
    x.agent_uid = Some(1001);
    assert_eq!(check_agent_identity(&c, &x, None), Ok(()));
    assert_eq!(runs_as(&c), "wp-agent");
}

// ---- 3: the server's secrets ----

#[test]
fn p3_roots_equal_under_and_above_protected_dirs_refuse() {
    let t = tempfile::tempdir().unwrap();
    let config = t.path().join("config");
    let data = t.path().join("data");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let env_file = t.path().join(".env");
    std::fs::write(&env_file, "X=1").unwrap();
    let p = ProtectedPaths {
        config_dir: Some(config.clone()),
        data_dir: Some(data.clone()),
        env_file: Some(env_file.clone()),
        secrets_dir: None,
        extra: Vec::new(),
    };
    for bad in [
        config.clone(),
        config.join("sub/run"),
        data.join("x"),
        t.path().to_path_buf(),
        env_file.clone(),
        t.path().join("config/../data/y"),
    ] {
        let err = check_paths(std::slice::from_ref(&bad), &p).unwrap_err();
        assert_eq!(err.code(), "path_under_server_secrets", "{bad:?}");
    }
    let fine = t.path().join("elsewhere/runner-host");
    // A sibling that merely shares a name prefix is fine.
    let sibling = t.path().join("config-other");
    assert_eq!(
        check_paths(
            &[fine, sibling],
            &ProtectedPaths {
                config_dir: Some(config),
                ..ProtectedPaths::default()
            }
        ),
        Ok(())
    );
}

#[test]
fn p3_extra_protected_dirs_refuse() {
    let t = tempfile::tempdir().unwrap();
    let files = t.path().join("files");
    std::fs::create_dir_all(&files).unwrap();
    let list = std::env::join_paths([t.path().join("other"), files.clone()]).unwrap();
    let p = ProtectedPaths {
        extra: ProtectedPaths::extra_from(Some(&list)),
        ..ProtectedPaths::default()
    };
    assert_eq!(p.extra.len(), 2);
    for bad in [files.clone(), files.join("run")] {
        assert_eq!(
            check_paths(&[bad], &p).unwrap_err().code(),
            "path_under_server_secrets"
        );
    }
    assert!(ProtectedPaths::extra_from(None).is_empty());
    assert!(ProtectedPaths::extra_from(Some(std::ffi::OsStr::new(""))).is_empty());
}

#[cfg(unix)]
#[test]
fn p3_symlink_into_a_protected_dir_refuses() {
    let t = tempfile::tempdir().unwrap();
    let config = t.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let link = t.path().join("innocent");
    std::os::unix::fs::symlink(&config, &link).unwrap();
    let p = ProtectedPaths {
        config_dir: Some(config),
        ..ProtectedPaths::default()
    };
    assert!(check_paths(&[link.join("run")], &p).is_err());
}

#[test]
fn p3_env_allow_list_drops_wrapt_and_docker_host() {
    let parent = [
        ("PATH", "/usr/bin"),
        ("LANG", "C"),
        ("LC_ALL", "C"),
        ("TERM", "xterm"),
        ("HOME", "/home/server"),
        ("WRAPT__DATABASE__URL", "postgres://secret.example"),
        ("WRAPT_TOKEN", "x"),
        ("DOCKER_HOST", "unix:///var/run/docker.sock"),
        ("AWS_SECRET_ACCESS_KEY", "x"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()));
    let env = build_env(parent, Path::new("/home/wp-agent"), "sb1");
    let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        ["PATH", "LANG", "LC_ALL", "TERM", "HOME", "WRAPT_SANDBOX_ID"]
    );
    assert!(env.contains(&("HOME".to_owned(), "/home/wp-agent".to_owned())));
    assert!(env.contains(&("WRAPT_SANDBOX_ID".to_owned(), "sb1".to_owned())));
}

// ---- 4: container sockets ----

#[test]
fn p4_host_daemon_without_the_key_is_none_and_with_two_members_refuses() {
    assert_eq!(docker_in_thread(&cfg(), &ctx()), Ok(DockerInThread::None));
    let mut c = cfg();
    c.allow_host_daemon = true;
    assert_eq!(docker_in_thread(&c, &ctx()), Ok(DockerInThread::HostDaemon));
    let mut two = ctx();
    two.instance_members = Some(2);
    assert_eq!(
        docker_in_thread(&c, &two),
        Err(Refusal::HostDaemonWithMembers)
    );
    two.instance_members = None;
    assert_eq!(
        docker_in_thread(&c, &two),
        Err(Refusal::HostDaemonWithMembers)
    );
}

#[test]
fn p4_accessible_socket_outside_the_run_dir_refuses() {
    let t = tempfile::tempdir().unwrap();
    // A temp file stands in for a daemon socket the test's own uid can use.
    let sock = t.path().join("docker.sock");
    std::fs::write(&sock, "").unwrap();
    let list = vec![t.path().join("absent.sock"), sock.clone()];
    let err = check_container_sockets(&list, &Open(vec![sock.clone()]), DockerInThread::None)
        .unwrap_err();
    assert_eq!(
        err,
        Refusal::ContainerSocketAccessible {
            socket: sock.clone()
        }
    );
    assert_eq!(
        check_container_sockets(&list, &Never, DockerInThread::None),
        Ok(())
    );
    // Deliberately allowed host daemon is not refused.
    assert_eq!(
        check_container_sockets(&list, &Open(vec![sock]), DockerInThread::HostDaemon),
        Ok(())
    );
}

#[test]
fn p4_default_socket_list_names_the_known_daemons() {
    let l = default_socket_paths(
        Some(Path::new("/home/a")),
        Some(Path::new("/run/user/1000")),
    );
    for want in [
        "/var/run/docker.sock",
        "/run/docker.sock",
        "/home/a/.docker/run/docker.sock",
        "/run/user/1000/docker.sock",
        "/run/podman/podman.sock",
        "/var/run/podman/podman.sock",
        "/run/user/1000/podman/podman.sock",
    ] {
        assert!(l.contains(&PathBuf::from(want)), "{want}");
    }
}

// ---- 5, 6, 7 ----

#[test]
fn p5_loop_without_allow_loops_refuses() {
    let mut x = ctx();
    x.kind = BindingKind::Loop;
    assert_eq!(check_loop(&cfg(), &x), Err(Refusal::LoopsNotAllowed));
    let mut c = cfg();
    c.allow_loops = true;
    assert_eq!(check_loop(&c, &x), Ok(()));
    assert_eq!(check_loop(&cfg(), &ctx()), Ok(()));
}

#[test]
fn p6_foreign_owner_refuses() {
    let mut x = ctx();
    x.instance_members = Some(3);
    x.binding_owner_handle = Some("bo".into());
    let mut c = cfg();
    c.allowed_users = vec!["ana".into()]; // the claimant is listed, the binding owner is not
    assert_eq!(
        check_owner(&c, &x),
        Err(Refusal::ForeignOwner { owner: "bo".into() })
    );
    c.allowed_users.push("bo".into());
    assert_eq!(check_owner(&c, &x), Ok(()));
    x.instance_members = None;
    assert_eq!(check_owner(&c, &x), Err(Refusal::MembersUnknown));
}

#[test]
fn p7_missing_audit_user_is_not_ready() {
    assert_eq!(check_ready(None), Err(Refusal::AuditUserMissing));
    assert_eq!(check_ready(Some("  ")), Err(Refusal::AuditUserMissing));
    assert_eq!(check_ready(Some("wp-agent")), Ok(()));
}

// ---- B1: memory-backed runtime directory ----

#[test]
fn b1_runtime_dir_must_be_memory_backed() {
    let p = Path::new("/run/user/1000/wp");
    assert_eq!(verify_memory_backed(p, &Fs("tmpfs")), Ok(()));
    assert_eq!(verify_memory_backed(p, &Fs("ramfs")), Ok(()));
    let err = verify_memory_backed(p, &Fs("ext4")).unwrap_err();
    assert_eq!(
        err,
        Refusal::RuntimeDirNotMemory {
            path: p.to_path_buf(),
            fs_type: "ext4".into()
        }
    );
    // Unknown type is not trusted.
    struct Unknown;
    impl FsTypeProbe for Unknown {
        fn fs_type(&self, _: &Path) -> Option<String> {
            None
        }
    }
    assert!(verify_memory_backed(p, &Unknown).is_err());
}

#[test]
fn b1_no_memory_backed_candidate_refuses_without_fallback() {
    let c = [PathBuf::from("/run/user/1000"), PathBuf::from("/dev/shm")];
    assert_eq!(
        pick_runtime_dir(&c, &Fs("ext4")),
        Err(Refusal::NoMemoryBackedRuntimeDir)
    );
    assert_eq!(
        pick_runtime_dir(&c, &Fs("tmpfs")),
        Ok(PathBuf::from("/run/user/1000"))
    );
    assert_eq!(
        pick_runtime_dir(&[], &Fs("tmpfs")),
        Err(Refusal::NoMemoryBackedRuntimeDir)
    );
}

#[test]
fn b1_fs_type_comes_from_the_longest_mount() {
    let mounts = "rootfs / ext4 rw 0 0\ntmpfs /run tmpfs rw 0 0\ntmpfs /run/user/1000 tmpfs rw 0 0\n/dev/sda1 /run/data ext4 rw 0 0\n";
    assert_eq!(
        fs_type_from_mounts(mounts, Path::new("/run/user/1000/wp")).as_deref(),
        Some("tmpfs")
    );
    assert_eq!(
        fs_type_from_mounts(mounts, Path::new("/run/data/x")).as_deref(),
        Some("ext4")
    );
    assert_eq!(
        fs_type_from_mounts(mounts, Path::new("/home/a")).as_deref(),
        Some("ext4")
    );
}

// ---- combined evaluation ----

#[test]
fn evaluate_collects_every_refusal_in_prohibition_order_and_passes_clean() {
    let t = tempfile::tempdir().unwrap();
    let run = t.path().join("run");
    let protected = ProtectedPaths {
        config_dir: Some(t.path().join("cfg")),
        ..ProtectedPaths::default()
    };
    let runtime = [PathBuf::from("/run/user/1000")];
    let good = Environment {
        protected: &protected,
        run_paths: std::slice::from_ref(&run),
        sockets: &[],
        socket_probe: &Never,
        login_accounts: Some(1),
        runtime_candidates: &runtime,
        fs_probe: &Fs("tmpfs"),
    };
    assert!(evaluate(&cfg(), &ctx(), &good).is_empty());

    let mut x = ctx();
    x.kind = BindingKind::Loop;
    x.instance_members = Some(2);
    let sock = PathBuf::from("/var/run/docker.sock");
    let bad_runtime = [PathBuf::from("/tmp")];
    let bad = Environment {
        sockets: std::slice::from_ref(&sock),
        socket_probe: &Open(vec![sock.clone()]),
        runtime_candidates: &bad_runtime,
        fs_probe: &Fs("ext4"),
        ..good
    };
    let codes: Vec<&str> = evaluate(
        &HostConfig {
            enabled: true,
            ..HostConfig::default()
        },
        &x,
        &bad,
    )
    .iter()
    .map(Refusal::code)
    .collect();
    assert_eq!(
        codes,
        [
            "shared_server",
            "server_user_unacknowledged",
            "no_memory_backed_runtime_dir",
            "container_socket_accessible",
            "loops_not_allowed",
            "foreign_owner",
        ]
    );
}

#[test]
fn every_refusal_has_a_code_and_a_plain_sentence() {
    let all = [
        Refusal::NotEnabled,
        Refusal::MembersUnknown,
        Refusal::SharedServer {
            owner: "ana".into(),
        },
        Refusal::ControlPlaneIsRoot,
        Refusal::AgentUserIsRoot,
        Refusal::ServerUserUnacknowledged,
        Refusal::MultiAccountWithoutAgentUser { accounts: 2 },
        Refusal::PathUnderServerSecrets {
            path: "/a".into(),
            protected: "/b".into(),
        },
        Refusal::ContainerSocketAccessible {
            socket: "/s".into(),
        },
        Refusal::HostDaemonWithMembers,
        Refusal::LoopsNotAllowed,
        Refusal::ForeignOwner { owner: "bo".into() },
        Refusal::AuditUserMissing,
        Refusal::NoMemoryBackedRuntimeDir,
        Refusal::RuntimeDirNotMemory {
            path: "/p".into(),
            fs_type: "ext4".into(),
        },
    ];
    let mut codes = std::collections::HashSet::new();
    for r in &all {
        assert!(codes.insert(r.code()));
        assert!(r.message().ends_with('.') && !r.message().contains('{'));
        assert!((1..=7).contains(&r.prohibition()));
        assert!(r.to_string().starts_with(r.code()));
    }
}

// ---- review m1: the same layering as the application ----

fn env_of(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn m1_environment_overrides_layer_over_the_file_like_the_application() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("selfhost.toml");
    std::fs::write(
        &file,
        "[runners.host]\nagent_user = \"agent\"\nallowed_users = [\"ana\"]\n",
    )
    .unwrap();
    // Nothing in the file enables it; the environment route does, and keeps the file's keys.
    let c = HostConfig::load_layered(
        &file,
        env_of(&[
            ("WORKPLACE__RUNNERS__HOST__ENABLED", "true"),
            ("WORKPLACE__RUNNERS__HOST__ALLOW_LOOPS", "1"),
            ("WORKPLACE__RUNNERS__HOST__ROOT", "/srv/runner"),
            ("WORKPLACE__RUNNERS__HOST__ALLOWED_USERS", "bo, cy"),
            ("WRAPT__DATABASE__URL", "postgres://x.example/db"),
            ("PATH", "/usr/bin"),
        ]),
    );
    assert!(c.enabled && c.allow_loops);
    assert_eq!(c.agent_user.as_deref(), Some("agent"));
    assert_eq!(c.root, Some(PathBuf::from("/srv/runner")));
    assert_eq!(c.allowed_users, vec!["bo".to_owned(), "cy".to_owned()]);
    // The environment wins over the file; an absent file is fine.
    let off = HostConfig::load_layered(
        &dir.path().join("absent.toml"),
        env_of(&[("WORKPLACE__RUNNERS__HOST__ENABLED", "false")]),
    );
    assert!(!off.enabled);
    // A bad value or an unknown key fails closed to the disabled default, like a bad file.
    for bad in [
        ("WORKPLACE__RUNNERS__HOST__ENABLED", "maybe"),
        ("WORKPLACE__RUNNERS__HOST__BOGUS", "1"),
    ] {
        assert_eq!(
            HostConfig::load_layered(&file, env_of(&[bad])),
            HostConfig::default(),
            "{bad:?}"
        );
    }
}

// ---- ADR-0124: three generations of the prefix, the newest spelling of a key wins ----

fn host_with(env: &[(&str, &str)]) -> HostConfig {
    let dir = tempfile::tempdir().unwrap();
    HostConfig::load_layered(&dir.path().join("absent.toml"), env_of(env))
}

#[test]
fn each_prefix_generation_alone_overrides_the_file() {
    for prefix in ["WRAPT", "WORKPLACE", "HARNESS"] {
        let key = format!("{prefix}__RUNNERS__HOST__ENABLED");
        assert!(host_with(&[(&key, "true")]).enabled, "{prefix}");
    }
}

#[test]
fn the_newest_prefix_wins_a_conflict_per_key() {
    let c = host_with(&[
        ("HARNESS__RUNNERS__HOST__ENABLED", "true"),
        ("WORKPLACE__RUNNERS__HOST__ENABLED", "true"),
        ("WRAPT__RUNNERS__HOST__ENABLED", "false"),
        ("HARNESS__RUNNERS__HOST__ROOT", "/old"),
        ("WORKPLACE__RUNNERS__HOST__ALLOW_LOOPS", "true"),
    ]);
    assert!(!c.enabled);
    assert!(c.allow_loops, "a key set in one generation still counts");
    assert_eq!(c.root, Some(PathBuf::from("/old")));
}

#[test]
fn an_empty_newer_value_wins() {
    let c = host_with(&[
        ("WORKPLACE__RUNNERS__HOST__ALLOWED_USERS", "ana"),
        ("WRAPT__RUNNERS__HOST__ALLOWED_USERS", ""),
        ("HARNESS__RUNNERS__HOST__ROOT", "/old"),
        ("WORKPLACE__RUNNERS__HOST__ROOT", ""),
    ]);
    assert!(c.allowed_users.is_empty());
    assert_eq!(c.root, None);
}

#[test]
fn an_invalid_older_value_that_a_newer_one_overrides_does_not_fail_the_load() {
    let c = host_with(&[
        ("HARNESS__RUNNERS__HOST__ENABLED", "maybe"),
        ("WRAPT__RUNNERS__HOST__ENABLED", "true"),
        ("HARNESS__RUNNERS__HOST__BOGUS", "1"),
        ("WORKPLACE__RUNNERS__HOST__ALLOW_LOOPS", "perhaps"),
        ("WRAPT__RUNNERS__HOST__ALLOW_LOOPS", "yes"),
    ]);
    // The unknown key has no newer spelling, so it still fails closed.
    assert_eq!(c, HostConfig::default());
    let c = host_with(&[
        ("HARNESS__RUNNERS__HOST__ENABLED", "maybe"),
        ("WRAPT__RUNNERS__HOST__ENABLED", "true"),
        ("WORKPLACE__RUNNERS__HOST__ALLOW_LOOPS", "perhaps"),
        ("WRAPT__RUNNERS__HOST__ALLOW_LOOPS", "yes"),
    ]);
    assert!(c.enabled && c.allow_loops);
    // An invalid winner still fails closed.
    assert_eq!(
        host_with(&[
            ("WORKPLACE__RUNNERS__HOST__ENABLED", "true"),
            ("WRAPT__RUNNERS__HOST__ENABLED", "maybe"),
        ]),
        HostConfig::default()
    );
}

#[test]
fn every_prefix_counts_as_a_host_runner_override() {
    let env = env_of(&[
        ("WRAPT__RUNNERS__HOST__ENABLED", "true"),
        ("WORKPLACE__RUNNERS__HOST__ROOT", "/r"),
        ("HARNESS__RUNNERS__HOST__ALLOW_LOOPS", "1"),
        ("WRAPT__DB__URL", "x"),
    ]);
    assert_eq!(HostConfig::count_env_overrides(&env), 3);
}
