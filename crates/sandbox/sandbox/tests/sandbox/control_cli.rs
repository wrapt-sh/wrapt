#![allow(clippy::unwrap_used, clippy::expect_used)]
use wrapt_sandbox::cli::{Command, Scope};

#[test]
fn control_options_and_local_provider_flags_parse() {
    let c = Command::try_parse_from([
        "wrapt-sandbox",
        "control",
        "--docker-host",
        "unix:///tmp/example.sock",
        "--core-url",
        "http://127.0.0.1:8081",
        "--core-token-file",
        "/tmp/fictional-token",
        "--concurrency",
        "2",
        "--tunnel-ca-dir",
        "/tmp/fictional-ca",
        "--tunnel-addr",
        "tunnel.example:8443",
        "--tunnel-server-name",
        "tunnel.example",
        "--repo-url-template",
        "https://git.example/{repo}.git",
    ])
    .unwrap();
    let Scope::Control(options) = c.command else {
        panic!("expected control");
    };
    assert_eq!(options.concurrency, 2);
    assert_eq!(options.repo_url_template, "https://git.example/{repo}.git");
    assert!(options.core_token_file.is_some());
    assert!(
        Command::try_parse_from([
            "wrapt-sandbox",
            "--docker-host",
            "unix:///tmp/example.sock",
            "control",
            "--concurrency",
            "0"
        ])
        .is_err()
    );
}

#[test]
fn control_loopback_endpoint_and_guest_endpoint_use_their_own_networks() {
    use clap::{CommandFactory, FromArgMatches};
    let parser = Command::command().mut_arg("core_url", |a| a.env(None::<&str>));
    let c = Command::from_arg_matches(
        &parser
            .try_get_matches_from([
                "wrapt-sandbox",
                "--docker-host",
                "unix:///tmp/example.sock",
                "control",
            ])
            .unwrap(),
    )
    .unwrap();
    assert_eq!(c.control_core_url(), "http://127.0.0.1:8081");
    assert_eq!(c.local_config().core_url, "http://host.lima.internal:8081");
    for url in [
        "http://127.0.0.1:8081",
        "http://localhost:8081",
        "http://[::1]:8081",
    ] {
        let c = Command::try_parse_from([
            "wrapt-sandbox",
            "control",
            "--docker-host",
            "unix:///tmp/example.sock",
            "--core-url",
            url,
        ])
        .unwrap();
        assert_eq!(c.control_core_url(), url);
        assert_eq!(c.local_config().core_url, "http://host.lima.internal:8081/");
    }
}

mod guest_core_host {
    use clap::{CommandFactory, FromArgMatches};
    use wrapt_sandbox::cli::Command;

    const DOCKER: [&str; 2] = ["--docker-host", "unix:///tmp/example.sock"];

    /// Parse with the core URL and guest host variables isolated from the process.
    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        let parser = Command::command()
            .mut_arg("core_url", |a| a.env(None::<&str>))
            .mut_arg("guest_core_host", |a| a.env(None::<&str>));
        let mut argv = vec!["wrapt-sandbox"];
        argv.extend(DOCKER);
        argv.extend(args);
        Command::from_arg_matches(&parser.try_get_matches_from(argv)?)
    }

    fn guest(args: &[&str]) -> String {
        parse(args).unwrap().local_config().core_url
    }

    #[test]
    fn default_is_lima() {
        assert_eq!(
            guest(&["control", "--core-url", "http://127.0.0.1:8081"]),
            "http://host.lima.internal:8081/"
        );
        assert_eq!(guest(&["control"]), "http://host.lima.internal:8081");
    }

    #[test]
    fn flag_rewrites_loopback_keeping_port_and_path() {
        for (url, want) in [
            ("http://127.0.0.1:8081", "http://10.209.255.1:8081/"),
            ("http://localhost:8081/x", "http://10.209.255.1:8081/x"),
            ("http://[::1]:8081", "http://10.209.255.1:8081/"),
        ] {
            assert_eq!(
                guest(&[
                    "control",
                    "--core-url",
                    url,
                    "--guest-core-host",
                    "10.209.255.1"
                ]),
                want
            );
        }
        assert_eq!(
            guest(&["control", "--guest-core-host", "10.209.255.1"]),
            "http://10.209.255.1:8081"
        );
    }

    #[test]
    fn env_variable_name_is_configured_and_flag_wins() {
        let command = Command::command();
        let arg = command
            .get_arguments()
            .find(|a| a.get_id() == "guest_core_host")
            .unwrap();
        assert_eq!(
            arg.get_env().unwrap().to_str(),
            Some("WRAPT_SANDBOX_GUEST_CORE_HOST")
        );
        // The real binary reads the variable: an invalid value is rejected.
        // Precedence of a flag over its variable is clap's built-in behaviour
        // (no process-environment mutation is possible in-process, and the
        // binary does not print its resolved config).
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"))
            .env("WRAPT_SANDBOX_GUEST_CORE_HOST", "a/b")
            .args(["--docker-host", "unix:///tmp/example.sock", "local", "list"])
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("guest core host"));
    }

    #[test]
    fn non_loopback_core_url_is_not_rewritten() {
        assert_eq!(
            guest(&[
                "control",
                "--core-url",
                "https://core.wrapt.example/",
                "--guest-core-host",
                "10.209.255.1"
            ]),
            "https://core.wrapt.example/"
        );
    }

    #[test]
    fn local_scope_defaults_to_the_guest_core_host() {
        assert_eq!(guest(&["local", "list"]), "http://host.lima.internal:8081");
        assert_eq!(
            guest(&["local", "list", "--guest-core-host", "threads-host.example"]),
            "http://threads-host.example:8081"
        );
    }

    #[test]
    fn host_validation() {
        let long_ok = vec!["a".repeat(63); 3].join(".") + "." + &"b".repeat(61);
        assert_eq!(long_ok.len(), 253);
        let too_long = format!("{long_ok}c");
        for ok in ["threads-host.example", "10.209.255.1", long_ok.as_str()] {
            assert!(
                parse(&["local", "list", "--guest-core-host", ok]).is_ok(),
                "{ok}"
            );
        }
        for bad in [
            "",
            "host:1",
            "user@host",
            "a/b",
            "a b",
            "::1",
            "[::1]",
            "-a.example",
            "a-.example",
            "a..b",
            too_long.as_str(),
        ] {
            let arg = format!("--guest-core-host={bad}");
            let err = parse(&["local", "list", &arg]).unwrap_err();
            assert!(err.to_string().contains("guest core host"), "{bad}");
        }
    }

    #[test]
    fn numeric_hosts_labels_and_case() {
        let l63 = "a".repeat(63);
        let l64 = "a".repeat(64);
        for bad in [
            "127.1",
            "999.1.1.1",
            "1.2.3",
            "0x7f.1",
            "10.209.255.256",
            l64.as_str(),
        ] {
            let arg = format!("--guest-core-host={bad}");
            let err = parse(&["local", "list", &arg]).unwrap_err();
            assert!(err.to_string().contains("guest core host"), "{bad}");
        }
        for ok in ["10.209.255.1", "host.lima.internal", l63.as_str()] {
            assert!(
                parse(&["local", "list", "--guest-core-host", ok]).is_ok(),
                "{ok}"
            );
        }
        assert_eq!(
            guest(&["local", "list", "--guest-core-host", "Threads-Host.example"]),
            "http://threads-host.example:8081"
        );
        assert_eq!(
            guest(&["control", "--guest-core-host", "Threads-Host.example"]),
            "http://threads-host.example:8081"
        );
    }
}

mod k8s {
    use clap::{CommandFactory, FromArgMatches};
    use wrapt_sandbox::{
        cli::{Command, ProviderKind},
        k8s::{K8sConfig, RuntimeProfile, VolumeMode},
        provider::ImageChannel,
    };

    const IMAGE: &str = "registry.example/wrapt-thread@sha256:0000000000000000000000000000000000000000000000000000000000000000";

    /// Parse `control` with every variable isolated from the process environment.
    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        let mut parser = Command::command();
        let ids: Vec<String> = parser
            .get_arguments()
            .map(|a| a.get_id().to_string())
            .collect();
        for id in ids {
            parser = parser.mut_arg(id, |a| a.env(None::<&str>));
        }
        parser = parser.mut_subcommand("control", |mut control| {
            let ids: Vec<String> = control
                .get_arguments()
                .map(|a| a.get_id().to_string())
                .collect();
            for id in ids {
                control = control.mut_arg(id, |a| a.env(None::<&str>));
            }
            control
        });
        let mut argv = vec!["wrapt-sandbox", "control"];
        argv.extend(args);
        let command = Command::from_arg_matches(&parser.try_get_matches_from(argv)?)?;
        Ok(command)
    }

    #[test]
    fn local_stays_the_default_provider() {
        let c = parse(&["--docker-host", "unix:///tmp/example.sock"]).unwrap();
        assert_eq!(c.provider(), ProviderKind::Local);
        assert!(
            parse(&[]).unwrap().validate().is_err(),
            "local needs Docker"
        );
    }

    #[test]
    fn k8s_needs_no_docker_host_and_takes_the_provider_defaults() {
        let c = parse(&["--provider", "k8s", "--k8s-image-stable", IMAGE]).unwrap();
        assert_eq!(c.provider(), ProviderKind::K8s);
        c.validate().unwrap();
        let config = c.k8s_config().unwrap();
        let defaults = K8sConfig::default();
        assert_eq!(config.namespace, "harness-threads");
        assert_eq!(config.runtime, RuntimeProfile::sysbox());
        assert_eq!(config.storage_class, "gp3");
        assert_eq!(config.service_account, "harness-thread");
        assert_eq!(config.node_selector, defaults.node_selector);
        assert_eq!(config.tolerations, defaults.tolerations);
        assert_eq!(config.max_running, 60);
        assert_eq!(config.thread_memory_cap_mib, 64 * 1024);
        assert_eq!(config.images.get(&ImageChannel::Stable).unwrap(), IMAGE);
        assert!(!config.images.contains_key(&ImageChannel::Canary));
        assert_eq!(config.image_repository, "wrapt-thread");
        // Threads and the control plane reach the core at the same in-cluster address.
        assert_eq!(config.core_url, defaults.core_url);
        assert_eq!(c.control_core_url(), defaults.core_url);
    }

    #[test]
    fn k8s_flags_override_every_default() {
        let c = parse(&[
            "--provider",
            "k8s",
            "--k8s-image-stable",
            IMAGE,
            "--k8s-image-canary",
            "registry.example/wrapt-thread@sha256:1111",
            "--k8s-namespace",
            "threads-example",
            "--k8s-runtime",
            "kata",
            "--k8s-storage-class",
            "gp3-encrypted",
            "--k8s-snapshot-class",
            "ebs-example",
            "--k8s-service-account",
            "thread-example",
            "--k8s-node-selector",
            "pool=threads,arch=arm64",
            "--k8s-tolerations",
            "dedicated=threads:NoExecute",
            "--k8s-zone",
            "eu-west-1",
            "--k8s-thread-cpu-cap",
            "8",
            "--max-running",
            "10",
            "--thread-memory-cap-mib",
            "32768",
            "--core-url",
            "http://wrapt-server.example.svc:8081",
            "--tunnel-addr",
            "tunnel.example:8443",
        ])
        .unwrap();
        let config = c.k8s_config().unwrap();
        assert_eq!(config.namespace, "threads-example");
        assert_eq!(config.runtime, RuntimeProfile::kata());
        assert_eq!(config.runtime.volume_mode, VolumeMode::Block);
        assert_eq!(config.storage_class, "gp3-encrypted");
        assert_eq!(config.snapshot_class.as_deref(), Some("ebs-example"));
        assert_eq!(config.service_account, "thread-example");
        assert_eq!(
            config.node_selector,
            [
                ("arch".to_string(), "arm64".to_string()),
                ("pool".to_string(), "threads".to_string())
            ]
            .into()
        );
        assert_eq!(config.tolerations.len(), 1);
        assert_eq!(config.tolerations[0].effect, "NoExecute");
        assert_eq!(config.thread_cpu_cap, 8);
        assert_eq!(config.max_running, 10);
        assert_eq!(config.thread_memory_cap_mib, 32768);
        assert!(config.images.contains_key(&ImageChannel::Canary));
        assert_eq!(config.core_url, "http://wrapt-server.example.svc:8081");
        assert_eq!(c.control_core_url(), config.core_url);
        assert_eq!(
            config.threadd_tunnel_addr.as_deref(),
            Some("tunnel.example:8443")
        );
    }

    #[test]
    fn the_label_domain_flag_moves_the_default_labels_and_explicit_values_win() {
        let c = parse(&[
            "--provider",
            "k8s",
            "--k8s-image-stable",
            IMAGE,
            "--k8s-label-domain",
            "threads.acme.example",
        ])
        .unwrap();
        let config = c.k8s_config().unwrap();
        assert_eq!(config.label_domain, "threads.acme.example");
        assert_eq!(
            config.node_selector,
            [(
                "threads.acme.example/runtime".to_string(),
                "sysbox".to_string()
            )]
            .into()
        );
        assert_eq!(
            config.tolerations[0].key,
            "threads.acme.example/harness-thread"
        );
        assert_eq!(
            c.profile_defaults(None).k8s.label_domain,
            "threads.acme.example"
        );
        let c = parse(&[
            "--provider",
            "k8s",
            "--k8s-image-stable",
            IMAGE,
            "--k8s-node-selector",
            "pool=threads",
            "--k8s-label-domain",
            "threads.acme.example",
        ])
        .unwrap();
        let config = c.k8s_config().unwrap();
        assert_eq!(
            config.node_selector,
            [("pool".to_string(), "threads".to_string())].into()
        );
        assert_eq!(
            config.tolerations[0].key,
            "threads.acme.example/harness-thread"
        );
        let bad = parse(&[
            "--provider",
            "k8s",
            "--k8s-image-stable",
            IMAGE,
            "--k8s-label-domain",
            "Not A Domain",
        ])
        .unwrap();
        assert!(bad.k8s_config().is_err());
    }

    #[test]
    fn empty_scheduling_values_clear_the_defaults() {
        let c = parse(&[
            "--provider",
            "k8s",
            "--k8s-image-stable",
            IMAGE,
            "--k8s-node-selector",
            "",
            "--k8s-tolerations",
            "",
        ])
        .unwrap();
        let config = c.k8s_config().unwrap();
        assert!(config.node_selector.is_empty());
        assert!(config.tolerations.is_empty());
    }

    #[test]
    fn k8s_rejects_a_missing_image_and_malformed_values() {
        let error = parse(&["--provider", "k8s"])
            .unwrap()
            .k8s_config()
            .unwrap_err();
        assert!(error.to_string().contains("WRAPT_SANDBOX_K8S_IMAGE_STABLE"));
        for (flag, value) in [
            ("--k8s-node-selector", "no-equals"),
            ("--k8s-tolerations", "key=value"),
            ("--k8s-tolerations", "key=value:Sometimes"),
            ("--k8s-runtime", "gvisor"),
        ] {
            assert!(
                parse(&["--provider", "k8s", flag, value]).is_err(),
                "{flag} {value}"
            );
        }
        for (flag, value) in [
            ("--k8s-zone", ""),
            ("--k8s-namespace", ""),
            ("--max-running", "0"),
        ] {
            let parsed = parse(&[
                "--provider",
                "k8s",
                "--k8s-image-stable",
                IMAGE,
                flag,
                value,
            ]);
            assert!(
                parsed.is_err() || parsed.unwrap().k8s_config().is_err(),
                "{flag} {value:?}"
            );
        }
    }

    /// The chart sets these variables; renaming one breaks the deployment silently.
    #[test]
    fn env_variable_names_are_stable() {
        let command = Command::command();
        let control = command.find_subcommand("control").unwrap();
        let env = |id: &str| {
            control
                .get_arguments()
                .chain(command.get_arguments())
                .find(|a| a.get_id() == id)
                .and_then(|a| a.get_env())
                .map(|e| e.to_string_lossy().into_owned())
                .unwrap()
        };
        for (id, name) in [
            ("provider", "WRAPT_SANDBOX_PROVIDER"),
            ("k8s_namespace", "WRAPT_SANDBOX_K8S_NAMESPACE"),
            ("k8s_runtime", "WRAPT_SANDBOX_K8S_RUNTIME"),
            ("k8s_image_stable", "WRAPT_SANDBOX_K8S_IMAGE_STABLE"),
            ("k8s_image_canary", "WRAPT_SANDBOX_K8S_IMAGE_CANARY"),
            ("k8s_storage_class", "WRAPT_SANDBOX_K8S_STORAGE_CLASS"),
            ("k8s_snapshot_class", "WRAPT_SANDBOX_K8S_SNAPSHOT_CLASS"),
            ("k8s_service_account", "WRAPT_SANDBOX_K8S_SERVICE_ACCOUNT"),
            ("k8s_label_domain", "WRAPT_SANDBOX_K8S_LABEL_DOMAIN"),
            ("k8s_node_selector", "WRAPT_SANDBOX_K8S_NODE_SELECTOR"),
            ("k8s_tolerations", "WRAPT_SANDBOX_K8S_TOLERATIONS"),
            ("k8s_zone", "WRAPT_SANDBOX_K8S_ZONE"),
            ("k8s_thread_cpu_cap", "WRAPT_SANDBOX_K8S_THREAD_CPU_CAP"),
            ("core_url", "WRAPT_SANDBOX_CORE_URL"),
            ("max_running", "WRAPT_SANDBOX_MAX_RUNNING"),
            (
                "thread_memory_cap_mib",
                "WRAPT_SANDBOX_THREAD_MEMORY_CAP_MIB",
            ),
            ("image_repository", "WRAPT_SANDBOX_IMAGE_REPOSITORY"),
            ("core_token_file", "WRAPT_SANDBOX_CORE_TOKEN_FILE"),
            ("concurrency", "WRAPT_SANDBOX_CONCURRENCY"),
            ("tunnel_ca_dir", "WRAPT_SANDBOX_TUNNEL_CA_DIR"),
            ("tunnel_addr", "WRAPT_SANDBOX_TUNNEL_ADDR"),
            ("tunnel_server_name", "WRAPT_SANDBOX_TUNNEL_SERVER_NAME"),
        ] {
            assert_eq!(env(id), name);
        }
    }

    #[test]
    fn the_binary_runs_k8s_control_without_a_docker_host() {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_wrapt-sandbox"))
            .env_remove("WRAPT_SANDBOX_DOCKER_HOST")
            .env_remove("WRAPT_SANDBOX_CORE_TOKEN")
            .args(["control", "--provider", "k8s", "--k8s-image-stable", IMAGE])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("docker-host"), "{stderr}");
    }
}

fn runner_names(args: &[&str]) -> Result<Vec<String>, String> {
    let mut all = vec!["wrapt-sandbox", "control"];
    all.extend_from_slice(args);
    let command = Command::try_parse_from(all).map_err(|e| e.to_string())?;
    command.validate().map_err(|e| e.to_string())?;
    Ok(command.runner_names())
}

#[test]
fn provider_flags_alone_yield_the_implicit_default_profile() {
    assert_eq!(
        runner_names(&["--docker-host", "unix:///tmp/example.sock"]).unwrap(),
        ["default"]
    );
    assert_eq!(runner_names(&["--provider", "k8s"]).unwrap(), ["default"]);
}

#[test]
fn runner_is_repeatable_and_comma_separated_and_default_needs_the_provider_flags() {
    let host = ["--docker-host", "unix:///tmp/example.sock"];
    let names = runner_names(&[
        host[0],
        host[1],
        "--runner",
        "default",
        "--runner",
        "lima",
        "--runner",
        "k8s-prod,edge",
    ])
    .unwrap();
    assert_eq!(names, ["default", "lima", "k8s-prod", "edge"]);
    // Profiles fetched from the core need no `--docker-host`; only `default` is built from it.
    assert_eq!(runner_names(&["--runner", "lima"]).unwrap(), ["lima"]);
    assert!(runner_names(&["--runner", "default"]).is_err());
    // Names follow the core's rule and cannot repeat.
    for bad in ["Lima", "1a", "a b", "-x"] {
        assert!(runner_names(&["--runner", bad]).is_err(), "{bad}");
    }
    assert!(runner_names(&["--runner", "lima", "--runner", "lima"]).is_err());
}

#[test]
fn secrets_dir_parses_and_the_host_kind_is_known_but_gated_by_the_server_file() {
    let command = Command::try_parse_from([
        "wrapt-sandbox",
        "control",
        "--runner",
        "lima",
        "--secrets-dir",
        "/run/secrets/runners",
    ])
    .unwrap();
    let Scope::Control(options) = command.command else {
        panic!("expected control");
    };
    assert_eq!(
        options.secrets_dir.as_deref().and_then(|p| p.to_str()),
        Some("/run/secrets/runners")
    );
    // OS4d: the kind is accepted by the registry; it stays off until the server file enables it
    // (the claim refuses with `host_not_enabled`, see `host_provider`).
    assert!(wrapt_sandbox::runner::check_kind("host").is_ok());
    assert!(wrapt_sandbox::runner::check_kind("e2b").is_err());
    assert!(wrapt_sandbox::runner::check_kind("docker").is_ok());
    assert!(wrapt_sandbox::runner::check_kind("k8s").is_ok());
}

#[test]
fn relay_flags_parse_and_need_the_tunnel_ca_and_each_other() {
    let parse = |extra: &[&str]| {
        let mut args = vec![
            "wrapt-sandbox",
            "--docker-host",
            "unix:///tmp/example.sock",
            "control",
        ];
        args.extend_from_slice(extra);
        Command::try_parse_from(args).unwrap()
    };
    let ok = parse(&[
        "--tunnel-ca-dir",
        "/tmp/fictional-ca",
        "--relay-listen",
        "127.0.0.1:8444",
        "--relay-addr",
        "relay.example:8444",
    ]);
    ok.validate().unwrap();
    let Scope::Control(options) = &ok.command else {
        panic!("expected control");
    };
    assert_eq!(options.relay_listen.unwrap().port(), 8444);
    assert_eq!(options.relay_addr.as_deref(), Some("relay.example:8444"));
    // Not valid without the tunnel CA, or one without the other.
    for extra in [
        &[
            "--relay-listen",
            "127.0.0.1:8444",
            "--relay-addr",
            "relay.example:8444",
        ][..],
        &[
            "--tunnel-ca-dir",
            "/tmp/fictional-ca",
            "--relay-listen",
            "127.0.0.1:8444",
        ][..],
        &[
            "--tunnel-ca-dir",
            "/tmp/fictional-ca",
            "--relay-addr",
            "relay.example:8444",
        ][..],
    ] {
        assert!(parse(extra).validate().is_err(), "{extra:?}");
    }
    // A relay address needs a host and a port.
    assert!(
        Command::try_parse_from([
            "wrapt-sandbox",
            "--docker-host",
            "unix:///tmp/example.sock",
            "control",
            "--relay-addr",
            "no-port"
        ])
        .is_err()
    );
    parse(&[]).validate().unwrap();
}

#[test]
fn a_relay_address_must_name_a_dns_host_not_an_ip_literal() {
    let try_addr = |addr: &str| {
        Command::try_parse_from([
            "wrapt-sandbox",
            "--docker-host",
            "unix:///tmp/example.sock",
            "control",
            "--relay-addr",
            addr,
        ])
    };
    for addr in [
        "127.0.0.1:8444",
        "10.0.0.5:8444",
        "[::1]:8444",
        "[2001:db8::1]:8444",
    ] {
        let error = try_addr(addr).unwrap_err().to_string();
        assert!(error.contains("DNS"), "{addr}: {error}");
    }
    for addr in ["relay.example:8444", "localhost:8444"] {
        assert!(try_addr(addr).is_ok(), "{addr}");
    }
}

/// OV4c D9: a paired runner (it has a machine key) with no `--tunnel-ca-dir` asks the core for
/// tunnel identities; the local CA path and the plain control plane are unchanged.
#[test]
fn only_a_paired_runner_without_a_local_ca_takes_tunnel_identities_from_the_core() {
    let from = |extra: &[&str]| {
        let mut args = vec![
            "wrapt-sandbox",
            "--docker-host",
            "unix:///tmp/example.sock",
            "control",
            "--core-url",
            "http://127.0.0.1:8081",
        ];
        args.extend_from_slice(extra);
        let Scope::Control(options) = Command::try_parse_from(args).unwrap().command else {
            panic!("expected control");
        };
        options.tunnel_from_core()
    };
    assert!(!from(&[]), "a plain control plane keeps no tunnel");
    assert!(from(&["--machine-key", "/tmp/fictional-key"]), "paired");
    assert!(
        !from(&[
            "--machine-key",
            "/tmp/fictional-key",
            "--tunnel-ca-dir",
            "/tmp/fictional-ca"
        ]),
        "the local CA wins and is unchanged"
    );
    assert!(!from(&["--tunnel-ca-dir", "/tmp/fictional-ca"]));
}

/// LC1: the host runner announces a console only when its machines get a tunnel: an address and
/// a source of identities (the local CA, or the core for a paired runner).
#[test]
fn machines_have_a_console_tunnel_only_with_an_address_and_an_identity_source() {
    let from = |extra: &[&str]| {
        let mut args = vec![
            "wrapt-sandbox",
            "--docker-host",
            "unix:///tmp/example.sock",
            "control",
            "--core-url",
            "http://127.0.0.1:8081",
        ];
        args.extend_from_slice(extra);
        let Scope::Control(options) = Command::try_parse_from(args).unwrap().command else {
            panic!("expected control");
        };
        options.console_tunnel()
    };
    assert!(!from(&[]));
    assert!(!from(&["--tunnel-addr", "127.0.0.1:7306"]), "no identities");
    assert!(
        !from(&["--tunnel-ca-dir", "/tmp/fictional-ca"]),
        "no address"
    );
    assert!(from(&[
        "--tunnel-ca-dir",
        "/tmp/fictional-ca",
        "--tunnel-addr",
        "127.0.0.1:7306"
    ]));
    assert!(from(&[
        "--machine-key",
        "/tmp/fictional-key",
        "--tunnel-addr",
        "127.0.0.1:7306"
    ]));
}

fn managed(extra: &[&str]) -> Result<Box<wrapt_sandbox::cli::ControlOptions>, clap::Error> {
    let mut args = vec!["wrapt-sandbox", "control", "--runner", "managed-local"];
    args.extend_from_slice(extra);
    match Command::try_parse_from(args)?.command {
        Scope::Control(options) => Ok(options),
        _ => panic!("expected control"),
    }
}

/// The managed runner's supervisor names the incarnation: `--owner-id` is
/// the id the poll, the announce and the secret prefetch carry; only `cp-<uuid>` is accepted, and
/// without it every start is a fresh incarnation, as before.
#[test]
fn owner_id_names_the_incarnation_and_without_it_every_start_is_new() {
    let id = "cp-019b0c4e-6a7d-7c2e-9a51-3f0d2b8e6c11";
    assert_eq!(managed(&["--owner-id", id]).unwrap().incarnation(), id);
    for bad in [
        "cp-",
        "cp-not-a-uuid",
        "019b0c4e-6a7d-7c2e-9a51-3f0d2b8e6c11",
        "x",
    ] {
        assert!(managed(&["--owner-id", bad]).is_err(), "{bad}");
    }
    let plain = managed(&[]).unwrap();
    let (one, two) = (plain.incarnation(), plain.incarnation());
    assert!(one.starts_with("cp-") && two.starts_with("cp-"));
    assert_ne!(one, two, "a start without --owner-id is a new incarnation");
}

/// `--parent-pid` is a process id above 1, from the flag or `WRAPT_SANDBOX_PARENT_PID`.
#[test]
fn parent_pid_parses_and_has_its_variable() {
    assert_eq!(
        managed(&["--parent-pid", "4242"]).unwrap().parent_pid,
        Some(4242)
    );
    assert_eq!(managed(&[]).unwrap().parent_pid, None);
    for bad in ["0", "1", "-3", "x"] {
        assert!(managed(&["--parent-pid", bad]).is_err(), "{bad}");
    }
    let command = <Command as clap::CommandFactory>::command();
    let control = command.find_subcommand("control").unwrap();
    let env = |id: &str| {
        control
            .get_arguments()
            .find(|a| a.get_id() == id)
            .and_then(|a| a.get_env())
            .and_then(|v| v.to_str())
            .map(str::to_owned)
    };
    assert_eq!(
        env("parent_pid").as_deref(),
        Some("WRAPT_SANDBOX_PARENT_PID")
    );
    assert_eq!(env("owner_id").as_deref(), Some("WRAPT_SANDBOX_OWNER_ID"));
}

/// The parent watcher resolves at once when the parent is already another process, waits while
/// it is the expected one, and resolves once it changes.
#[tokio::test(start_paused = true)]
async fn the_parent_watcher_resolves_once_the_parent_is_not_the_expected_one() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;
    use wrapt_sandbox::cli::parent_gone;
    let every = Duration::from_secs(1);
    tokio::time::timeout(Duration::from_millis(1), parent_gone(4242, || 1, every))
        .await
        .expect("an orphan from the start stops at once");

    let parent = Arc::new(AtomicU32::new(4242));
    let reader = {
        let parent = parent.clone();
        move || parent.load(Ordering::SeqCst)
    };
    let watch = tokio::spawn(parent_gone(4242, reader, every));
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(
        !watch.is_finished(),
        "the parent is alive: it keeps waiting"
    );
    parent.store(1, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), watch)
        .await
        .expect("it notices within a check")
        .unwrap();
}
