//! Daemon defaults, TLS name overrides and the Linux privilege boundary.
#![allow(clippy::unwrap_used)]

use clap::Parser;
use wrapt_threadd::{
    Settings,
    cli::{Cli, Command, user_from_status},
    tmux::Tmux,
};

#[test]
fn serve_defaults_and_server_name_override() {
    let Command::Serve(settings) = Cli::try_parse_from(["wrapt-threadd", "serve"])
        .unwrap()
        .command
    else {
        panic!("expected serve");
    };
    assert_eq!(settings.tunnel_addr, "tunnel.sb.wrapt.example:443");
    assert_eq!(settings.server_name().unwrap(), "tunnel.sb.wrapt.example");
    assert_eq!(settings.cert_dir.to_str().unwrap(), "/run/wrapt/tunnel");
    assert_eq!(
        settings.tmux_socket.to_str().unwrap(),
        "/run/wrapt/tmux.sock"
    );
    assert_eq!(settings.workdir.to_str().unwrap(), "/data/workspace");
    assert_eq!(settings.run_dir.to_str().unwrap(), "/run/wrapt/threadd");
    assert_eq!(settings.ssh_port, 22);
    assert_eq!(settings.data_root.to_str().unwrap(), "/data");
    assert_eq!(
        settings.thread_json.to_str().unwrap(),
        "/run/wrapt/thread.json"
    );
    assert_eq!(settings.socket_group, "dev");
    assert_eq!(
        settings.codex_auth_path.to_str().unwrap(),
        "/run/wrapt/codex-auth/auth.json"
    );
    assert_eq!(
        settings.credentials_file.to_str().unwrap(),
        "/run/wrapt/agent-credentials.env"
    );
    assert_eq!(
        settings.agent_env_file.to_str().unwrap(),
        "/etc/wrapt/agent.env"
    );
    assert_eq!(
        settings.environment_base_file.to_str().unwrap(),
        "/etc/wrapt/environment.base"
    );
    assert_eq!(
        settings.claude_skills_dir.to_str().unwrap(),
        "/etc/claude-code/.claude/skills"
    );
    assert_eq!(
        settings.claude_plugins_dir.to_str().unwrap(),
        "/opt/wrapt/plugins"
    );
    assert_eq!(
        settings.codex_skills_dir.to_str().unwrap(),
        "/etc/codex/skills"
    );
    assert_eq!(settings.mcp_listen.to_string(), "127.0.0.1:874");
    let Command::Serve(settings) = Cli::try_parse_from([
        "wrapt-threadd",
        "serve",
        "--tunnel-addr",
        "127.0.0.1:8000",
        "--tunnel-server-name",
        "tunnel.sb.wrapt.example",
        "--ssh-port",
        "2222",
        "--run-dir",
        "/tmp/threadd-recording-test",
        "--codex-auth-path",
        "/tmp/fictional/auth.json",
        "--credentials-file",
        "/tmp/fictional/credentials.env",
        "--agent-env-file",
        "/tmp/fictional/agent.env",
        "--environment-base-file",
        "/tmp/fictional/environment.base",
        "--mcp-listen",
        "127.0.0.1:0",
    ])
    .unwrap()
    .command
    else {
        panic!("expected serve");
    };
    assert_eq!(settings.server_name().unwrap(), "tunnel.sb.wrapt.example");
    assert_eq!(settings.ssh_port, 2222);
    assert_eq!(
        settings.codex_auth_path.to_str().unwrap(),
        "/tmp/fictional/auth.json"
    );
    assert_eq!(
        settings.credentials_file.to_str().unwrap(),
        "/tmp/fictional/credentials.env"
    );
    assert_eq!(
        settings.agent_env_file.to_str().unwrap(),
        "/tmp/fictional/agent.env"
    );
    assert_eq!(
        settings.environment_base_file.to_str().unwrap(),
        "/tmp/fictional/environment.base"
    );
    assert_eq!(settings.mcp_listen.port(), 0);
    assert_eq!(
        settings.run_dir.to_str().unwrap(),
        "/tmp/threadd-recording-test"
    );
    let settings = Settings {
        tunnel_addr: "[::1]:443".into(),
        ..Settings::default()
    };
    assert_eq!(settings.server_name().unwrap(), "::1");
    for address in [
        "",
        "host",
        ":443",
        "host:0",
        "host:00",
        "host:65536",
        "https://host:443",
    ] {
        assert!(
            Settings {
                tunnel_addr: address.into(),
                ..Settings::default()
            }
            .server_name()
            .is_err(),
            "{address}"
        );
    }
}

#[test]
fn only_linux_root_defaults_to_dev_and_explicit_user_wraps_every_tmux_command() {
    assert_eq!(
        user_from_status("Name:\tthreadd\nUid:\t0\t0\t0\t0\n"),
        Some("dev")
    );
    assert_eq!(user_from_status("Uid:\t1000\t1000\t1000\t1000\n"), None);
    assert_eq!(user_from_status(""), None);
    let tmux = Tmux::new(
        &Settings {
            tmux_user: Some("dev".into()),
            ..Settings::default()
        },
        "TH-27",
    )
    .unwrap();
    let argv: Vec<_> = tmux
        .command_argv()
        .into_iter()
        .map(|s| s.into_string().unwrap())
        .collect();
    assert_eq!(
        &argv[..5],
        [
            "setpriv",
            "--reuid=dev",
            "--regid=dev",
            "--init-groups",
            "tmux"
        ]
    );
    assert!(Tmux::new(&Settings::default(), "th-27").is_err());
}

#[test]
fn native_executables_are_configurable_and_local_commands_bypass_compatibility_dispatch() {
    let Command::Serve(settings) = Cli::try_parse_from([
        "wrapt-threadd",
        "serve",
        "--claude-binary",
        "/fictional/bin/claude",
        "--codex-binary",
        "/fictional/bin/codex",
        "--threadd-binary",
        "/fictional/bin/wrapt-threadd",
    ])
    .unwrap()
    .command
    else {
        panic!("expected serve");
    };
    assert_eq!(
        settings.claude_binary.to_str().unwrap(),
        "/fictional/bin/claude"
    );
    assert_eq!(
        settings.codex_binary.to_str().unwrap(),
        "/fictional/bin/codex"
    );
    assert_eq!(
        settings.threadd_binary.to_str().unwrap(),
        "/fictional/bin/wrapt-threadd"
    );
    for command in ["exec-agent", "agent-window"] {
        assert!(!wrapt_threadd::cli::compatibility(&[command.into()]));
    }
}

/// The host runner's flags (LC1): off by default (containers unchanged), and the spool cap and
/// the console's Claude settings file follow them.
#[test]
fn host_runner_flags_default_off_and_set_the_spool_and_console_settings() {
    use wrapt_threadd::recording::Config;
    let Command::Serve(settings) = Cli::try_parse_from(["wrapt-threadd", "serve"])
        .unwrap()
        .command
    else {
        panic!("expected serve");
    };
    assert!(!settings.pty_only);
    assert!(!settings.seed_agent_home);
    assert_eq!(settings.recording_spool_mib, None);
    assert_eq!(
        Config::for_settings(&settings).spool_bytes,
        wrapt_tunnel_api::timing::RECORDING_SPOOL_BYTES
    );
    assert_eq!(settings.claude_console_settings(), None);
    assert_eq!(settings.claude_unusable, None);
    let Command::Serve(settings) = Cli::try_parse_from([
        "wrapt-threadd",
        "serve",
        "--run-dir",
        "/tmp/fictional-run",
        "--pty-only",
        "--seed-agent-home",
        "--recording-spool-mib",
        "16",
        "--claude-unusable",
        "Claude Code is too old (fictional)",
    ])
    .unwrap()
    .command
    else {
        panic!("expected serve");
    };
    assert!(settings.pty_only);
    assert!(settings.seed_agent_home);
    assert_eq!(
        settings.claude_unusable.as_deref(),
        Some("Claude Code is too old (fictional)")
    );
    let config = Config::for_settings(&settings);
    assert_eq!(config.spool_bytes, 16 * 1024 * 1024);
    assert_eq!(config.run_dir.to_str().unwrap(), "/tmp/fictional-run");
    assert_eq!(
        settings
            .claude_console_settings()
            .unwrap()
            .to_str()
            .unwrap(),
        "/tmp/fictional-run/claude-console-settings.json"
    );
    assert!(Cli::try_parse_from(["wrapt-threadd", "serve", "--recording-spool-mib", "0"]).is_err());
}

/// PR review M1: a runner that serves terminals only (`--pty-only`, the host runner) reports no
/// ports as previews: on the host they are the person's own services, and its tunnel could not
/// carry them anyway.
#[test]
fn pty_only_switches_port_discovery_off() {
    let settings = Settings::default();
    assert_eq!(
        settings.port_discovery_root().unwrap().to_str().unwrap(),
        "/proc"
    );
    let settings = Settings {
        pty_only: true,
        ..Settings::default()
    };
    assert!(settings.port_discovery_root().is_none());
}
