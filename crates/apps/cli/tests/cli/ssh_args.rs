//! The exact D13 OpenSSH argv, including the shell boundary inside ProxyCommand.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::ffi::OsString;
use std::path::Path;

use clap::Parser;
use rstest::rstest;
use wrapt_cli::{Env, cli::Cli, config};

#[rstest]
#[case::server_flag(Some("https://app.wrapt.example"), None, "https://app.wrapt.example")]
#[case::environment(None, Some("https://app.wrapt.example"), "https://app.wrapt.example")]
#[case::default(None, None, config::DEFAULT_SERVER)]
fn ssh_builds_exact_arguments_and_quotes_the_proxy_executable(
    #[case] flag: Option<&str>,
    #[case] environment: Option<&str>,
    #[case] origin: &str,
) {
    let mut argv = vec!["harness"];
    if let Some(flag) = flag {
        argv.extend(["--server", flag]);
    }
    argv.extend(["thread", "ssh", "TH-1"]);
    let cli = Cli::try_parse_from(argv).unwrap();
    let mut env = Env::empty();
    if let Some(environment) = environment {
        env = env.with_var("WRAPT_URL", environment);
    }
    let server = config::resolve_server(cli.server.as_deref(), &env).unwrap();
    assert_eq!(server.origin, origin);
    let args = wrapt_cli::ssh::ssh_args(
        Path::new("/opt/engineer's tools/wrapt"),
        &server,
        "TH-1",
        Path::new("/home/test/.config/workplace/ssh/th-1"),
        Path::new("/home/test/.config/workplace/ssh/th-1-cert.pub"),
    )
    .unwrap();
    let proxy = format!(
        "ProxyCommand='/opt/engineer'\\''s tools/wrapt' --server '{origin}' thread ssh-proxy TH-1"
    );
    let expected: Vec<OsString> = [
        "-i",
        "/home/test/.config/workplace/ssh/th-1",
        "-o",
        "CertificateFile=/home/test/.config/workplace/ssh/th-1-cert.pub",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        &proxy,
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "ForwardAgent=no",
        "dev@th-1",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    assert_eq!(args, expected);
}
