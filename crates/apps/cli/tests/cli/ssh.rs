//! G8: SSH identities, renewal, binary transport and a real OpenSSH connection.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../support/ssh.rs"]
mod support;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;

use rstest::rstest;
use ssh_key::{Certificate, LineEnding, PrivateKey};
use support::{
    Gateway, Options, Process, Server, WAIT, certificate, key, now, wait_output, write_identity,
};
use wrapt_cli::{Env, Io, MemoryStore};

const GOLDEN: &str = "Host th-1\n  HostName th-1\nMatch host th-1 exec \"wrapt --server 'https://app.wrapt.example' thread ssh-refresh TH-1\"\n  User dev\n  IdentityFile ~/.config/wrapt/ssh/th-1\n  CertificateFile ~/.config/wrapt/ssh/th-1-cert.pub\n  IdentitiesOnly yes\n  ProxyCommand wrapt --server 'https://app.wrapt.example' thread ssh-proxy TH-1\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  ForwardAgent no\n";

async fn run(args: &[&str], env: Env) -> (u8, wrapt_cli::Captured) {
    let (io, captured) = Io::capture();
    let code = wrapt_cli::run_code(
        std::iter::once("harness").chain(args.iter().copied()),
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    (code, captured)
}

fn identity_matches(dir: &Path) -> PrivateKey {
    let private = PrivateKey::from_openssh(std::fs::read(dir.join("th-1")).unwrap()).unwrap();
    let cert =
        Certificate::from_openssh(&std::fs::read_to_string(dir.join("th-1-cert.pub")).unwrap())
            .unwrap();
    assert_eq!(cert.public_key(), private.public_key().key_data());
    cert.verify_signature().unwrap();
    private
}

fn permissions(path: &Path, mode: u32) {
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        mode,
        "{}",
        path.display()
    );
}

#[rstest]
#[case::server_flag(true)]
#[case::environment(false)]
#[tokio::test]
async fn ssh_print_config_default_directory_golden_and_private_identity(#[case] server_flag: bool) {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let (args, env) = if server_flag {
        (
            vec![
                "--server",
                server.url.as_str(),
                "thread",
                "ssh",
                "th-1",
                "--print-config",
            ],
            Env::empty()
                .with_var("HOME", temp.path().to_str().unwrap())
                .with_var("WRAPT_TOKEN", support::TOKEN),
        )
    } else {
        (
            vec!["thread", "ssh", "th-1", "--print-config"],
            server.env(temp.path()),
        )
    };
    assert_eq!(env.var("WRAPT_URL").is_none(), server_flag);
    let (code, output) = run(&args, env).await;
    assert_eq!(code, 0, "{}", output.stderr());
    assert_eq!(
        output.stdout(),
        GOLDEN.replace("https://app.wrapt.example", &server.url)
    );
    assert!(output.stderr().is_empty());
    let dir = temp.path().join(".config/wrapt/ssh");
    identity_matches(&dir);
    permissions(&dir, 0o700);
    permissions(&dir.join("th-1"), 0o600);
    permissions(&dir.join("th-1-cert.pub"), 0o600);
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 1);
    server.assert_requests();
}

#[tokio::test]
async fn ssh_print_config_custom_directory_golden_and_rewrites_identity() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let env = server
        .env(temp.path())
        .with_var("XDG_CONFIG_HOME", temp.path().to_str().unwrap());
    let dir = temp.path().join("wrapt/ssh");
    for _ in 0..2 {
        let previous = std::fs::read(dir.join("th-1")).ok();
        let (code, output) = run(&["thread", "ssh", "TH-1", "--print-config"], env.clone()).await;
        assert_eq!(code, 0, "{}", output.stderr());
        assert_eq!(
            output.stdout(),
            GOLDEN
                .replace("https://app.wrapt.example", &server.url)
                .replace("~/.config/wrapt/ssh", dir.to_str().unwrap())
        );
        identity_matches(&dir);
        if let Some(previous) = previous {
            assert_ne!(std::fs::read(dir.join("th-1")).unwrap(), previous);
        }
    }
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        2,
        "no temporary private keys remain"
    );
}

#[rstest]
#[case::server_flag(true)]
#[case::environment(false)]
#[tokio::test]
async fn ssh_executes_ssh_and_writes_private_files(#[case] server_flag: bool) {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let bin = temp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let fake = bin.join("ssh");
    // Reuse a trusted system executable to avoid macOS assessment of a new script.
    std::os::unix::fs::symlink("/bin/echo", &fake).unwrap();
    let mut command = server.command(temp.path());
    if server_flag {
        command
            .env_remove("WRAPT_URL")
            .args(["--server", &server.url]);
    }
    command.env("PATH", &bin).args(["thread", "ssh", "TH-1"]);
    let output = tokio::task::spawn_blocking(move || wait_output(command, None))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let dir = temp.path().join(".config/wrapt/ssh");
    identity_matches(&dir);
    permissions(&dir, 0o700);
    permissions(&dir.join("th-1"), 0o600);
    permissions(&dir.join("th-1-cert.pub"), 0o600);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.starts_with(&format!(
            "-i {} -o CertificateFile={} ",
            dir.join("th-1").display(),
            dir.join("th-1-cert.pub").display()
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            " --server '{}' thread ssh-proxy TH-1 ",
            server.url
        )),
        "{text}"
    );
    assert!(text.ends_with("-o ForwardAgent=no dev@th-1\n"), "{text}");
    server.assert_requests();
}

#[tokio::test]
async fn ssh_refresh_reuses_a_matching_certificate_with_more_than_two_minutes_left() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let dir = temp.path().join(".config/workplace/ssh");
    write_identity(&dir, &server.api.ca, 600);
    let before = std::fs::read(dir.join("th-1")).unwrap();
    let cert_before = std::fs::read(dir.join("th-1-cert.pub")).unwrap();
    let (code, output) = run(&["thread", "ssh-refresh", "TH-1"], server.env(temp.path())).await;
    assert_eq!(code, 0, "{}", output.stderr());
    assert!(output.stdout().is_empty());
    assert!(output.stderr().is_empty());
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(dir.join("th-1")).unwrap(), before);
    assert_eq!(
        std::fs::read(dir.join("th-1-cert.pub")).unwrap(),
        cert_before
    );
}

#[rstest]
#[case::under_two_minutes("soon")]
#[case::expired("expired")]
#[case::mismatched_key("mismatch")]
#[case::missing_files("missing")]
#[case::missing_certificate("missing-cert")]
#[case::missing_key("missing-key")]
#[case::malformed_certificate("malformed")]
#[tokio::test]
async fn ssh_refresh_renews_unusable_identities(#[case] condition: &str) {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    // Nothing on disk is a new installation: the new directory. Otherwise the pre-sweep one.
    let name = if condition == "missing" {
        "wrapt"
    } else {
        "workplace"
    };
    let dir = temp.path().join(".config").join(name).join("ssh");
    if condition != "missing" {
        let remaining = match condition {
            "soon" => 60,
            "expired" => -600,
            _ => 600,
        };
        write_identity(&dir, &server.api.ca, remaining);
        match condition {
            "mismatch" => {
                std::fs::write(
                    dir.join("th-1"),
                    key().to_openssh(LineEnding::LF).unwrap().as_bytes(),
                )
                .unwrap();
            }
            "missing-cert" => std::fs::remove_file(dir.join("th-1-cert.pub")).unwrap(),
            "missing-key" => std::fs::remove_file(dir.join("th-1")).unwrap(),
            "malformed" => std::fs::write(dir.join("th-1-cert.pub"), "broken certificate").unwrap(),
            _ => {}
        }
    }
    let before = std::fs::read(dir.join("th-1")).ok();
    let (code, output) = run(&["thread", "ssh-refresh", "TH-1"], server.env(temp.path())).await;
    assert_eq!(code, 0, "{}", output.stderr());
    assert!(output.stdout().is_empty());
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 1);
    identity_matches(&dir);
    if let Some(before) = before {
        assert_ne!(std::fs::read(dir.join("th-1")).unwrap(), before);
    }
    permissions(&dir.join("th-1"), 0o600);
    permissions(&dir.join("th-1-cert.pub"), 0o600);
    server.assert_requests();
}

#[tokio::test]
async fn ssh_refresh_preserves_identity_and_reports_the_api_problem_on_failure() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options {
        cert_error: true,
        ..Options::default()
    })
    .await;
    let dir = temp.path().join(".config/workplace/ssh");
    write_identity(&dir, &server.api.ca, -600);
    let before = std::fs::read(dir.join("th-1")).unwrap();
    let cert = std::fs::read(dir.join("th-1-cert.pub")).unwrap();
    let (code, output) = run(&["thread", "ssh-refresh", "TH-1"], server.env(temp.path())).await;
    assert_eq!(code, 5, "{}", output.stderr());
    assert!(output.stdout().is_empty());
    assert!(
        output
            .stderr()
            .contains("Certificate access was refused by the API.")
    );
    assert_eq!(std::fs::read(dir.join("th-1")).unwrap(), before);
    assert_eq!(std::fs::read(dir.join("th-1-cert.pub")).unwrap(), cert);
}

#[tokio::test]
async fn ssh_proxy_copies_binary_bytes_both_ways_and_closes_on_stdin_eof() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let bytes: Vec<u8> = (0..=255).cycle().take(256 * 1024).collect();
    let input = bytes.clone();
    let mut command = server.command(temp.path());
    command.args(["thread", "ssh-proxy", "TH-1"]);
    let output = tokio::task::spawn_blocking(move || wait_output(command, Some(input)))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, bytes);
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 0);
    assert_eq!(server.api.closes.load(Ordering::SeqCst), 1);
    assert!(!temp.path().join(".config").exists());
    assert_eq!(
        server.api.requests.lock().unwrap()[0].2,
        serde_json::json!({"kind":"ssh"})
    );
    server.assert_requests();
}

#[rstest]
#[case::ticket(true, "Ticket access was refused by the API.")]
#[case::upgrade(false, "The gateway refused the SSH upgrade.")]
#[tokio::test]
async fn ssh_proxy_reports_refused_ticket_and_upgrade_problems(
    #[case] ticket_error: bool,
    #[case] message: &str,
) {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options {
        gateway: Gateway::Refuse,
        ticket_error,
        cert_error: false,
    })
    .await;
    let mut command = server.command(temp.path());
    command.args(["thread", "ssh-proxy", "TH-1"]);
    let output = tokio::task::spawn_blocking(move || wait_output(command, None))
        .await
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains(message));
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 0);
    assert!(!temp.path().join(".config").exists());
}

#[tokio::test]
async fn ssh_proxy_exits_when_the_gateway_closes_with_stdin_still_open() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options {
        gateway: Gateway::Close,
        ..Options::default()
    })
    .await;
    let mut command = server.command(temp.path());
    command.args(["thread", "ssh-proxy", "TH-1"]);
    let output = tokio::task::spawn_blocking(move || support::wait_output_open_stdin(command))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"SSH closed\0\xff");
    assert!(output.stderr.is_empty());
}

#[tokio::test]
async fn ssh_rejects_thread_keys_that_could_escape_paths_or_shell_commands() {
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    for bad in ["../TH-1", "TH-1;true", "TH-1\nHost *", "T-1", "TH-"] {
        let (code, output) = run(&["thread", "ssh-refresh", bad], server.env(temp.path())).await;
        assert_eq!(code, 2, "{bad}: {}", output.stderr());
        assert!(output.stdout().is_empty());
    }
    assert_eq!(server.api.cert_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn ssh_real_openssh_renews_an_expired_certificate_before_loading_the_identity() {
    let sshd = Path::new("/usr/sbin/sshd");
    let available = sshd.is_file()
        && Command::new("ssh").arg("-V").output().is_ok()
        && Command::new("ssh-keygen").arg("-V").output().is_ok();
    if !available {
        assert!(
            std::env::var_os("CI").is_none(),
            "D17: ssh, ssh-keygen and /usr/sbin/sshd are required in CI"
        );
        writeln!(
            std::io::stderr(),
            "skip: SSH end-to-end test needs ssh, ssh-keygen and /usr/sbin/sshd"
        )
        .unwrap();
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    // macOS sshd resolves every parent directory through /var; use its canonical path.
    let home = temp.path().canonicalize().unwrap();
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = reservation.local_addr().unwrap();
    let server = Server::start(Options {
        gateway: Gateway::Sshd(addr),
        ..Options::default()
    })
    .await;
    let current_user = Command::new("id").arg("-un").output().unwrap();
    assert!(current_user.status.success());
    let user = String::from_utf8(current_user.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let ca = home.join("ca.pub");
    std::fs::write(&ca, server.api.ca.public_key().to_openssh().unwrap()).unwrap();
    let principals = home.join("principals");
    std::fs::write(&principals, "dev\n").unwrap();
    let host_key = home.join("host");
    let generated = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&host_key)
        .output()
        .unwrap();
    assert!(
        generated.status.success(),
        "{}",
        String::from_utf8_lossy(&generated.stderr)
    );
    let config = home.join("sshd_config");
    std::fs::write(&config, format!("ListenAddress 127.0.0.1\nPort {}\nHostKey {}\nTrustedUserCAKeys {}\nAuthorizedPrincipalsFile {}\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nAuthorizedKeysFile none\nUsePAM no\nStrictModes no\nPidFile none\n", addr.port(), host_key.display(), ca.display(), principals.display())).unwrap();
    let log_path = home.join("sshd.log");
    let log = std::fs::File::create(&log_path).unwrap();
    drop(reservation);
    let mut daemon = Process(
        Command::new(sshd)
            .args(["-D", "-e", "-f"])
            .arg(&config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(WAIT, async {
        loop {
            assert!(
                daemon.0.try_wait().unwrap().is_none(),
                "sshd exited: {}",
                std::fs::read_to_string(&log_path).unwrap()
            );
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("sshd did not listen within 20 seconds");
    let config_home = home.join("xdg");
    let mut print = server.command(&home);
    print
        .env("XDG_CONFIG_HOME", &config_home)
        .env_remove("WRAPT_URL")
        .args([
            "--server",
            &server.url,
            "thread",
            "ssh",
            "TH-1",
            "--print-config",
        ]);
    let printed = tokio::task::spawn_blocking(move || wait_output(print, None))
        .await
        .unwrap();
    assert!(
        printed.status.success(),
        "{}",
        String::from_utf8_lossy(&printed.stderr)
    );
    let ssh_config = home.join("ssh_config");
    std::fs::write(&ssh_config, printed.stdout).unwrap();
    let dir = config_home.join("wrapt/ssh");
    let private = PrivateKey::from_openssh(std::fs::read(dir.join("th-1")).unwrap()).unwrap();
    let expired = certificate(
        &server.api.ca,
        private.public_key(),
        now() - 3600,
        now() - 600,
    );
    std::fs::write(dir.join("th-1-cert.pub"), expired).unwrap();
    let before = server.api.cert_calls.load(Ordering::SeqCst);
    let bin = home.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_wrapt"), bin.join("wrapt")).unwrap();
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let mut ssh = Command::new("ssh");
    for (name, _) in std::env::vars() {
        if name.starts_with("WRAPT_") {
            ssh.env_remove(name);
        }
    }
    ssh.env("XDG_CONFIG_HOME", &config_home)
        .env("HOME", &home)
        .env("PATH", path)
        .env("WRAPT_TOKEN", support::TOKEN)
        .args(["-F"])
        .arg(&ssh_config)
        .args(["-l", &user, "th-1", "true"]);
    let output = tokio::task::spawn_blocking(move || wait_output(ssh, None))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "ssh: {}\nsshd: {}",
        String::from_utf8_lossy(&output.stderr),
        std::fs::read_to_string(&log_path).unwrap()
    );
    assert!(
        server.api.cert_calls.load(Ordering::SeqCst) > before,
        "Match exec must renew before OpenSSH loads certificates"
    );
    assert_eq!(server.api.ticket_calls.load(Ordering::SeqCst), 1);
    identity_matches(&dir);
    server.assert_requests();
}

#[tokio::test]
async fn ssh_refresh_renews_the_harness_identity_in_place_and_writes_no_new_directory() {
    // Existing SSH configs point at ~/.config/harness/ssh (ADR-0113 shim, ADR-0124): the
    // certificate is renewed there, and the new directory is for new installations only.
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let legacy = temp.path().join(".config/harness/ssh");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("th-1"), "stale").unwrap();
    std::fs::write(legacy.join("th-1-cert.pub"), "stale").unwrap();
    let env = server.env(temp.path());
    let (code, output) = run(&["thread", "ssh", "th-1", "--print-config"], env).await;
    assert_eq!(code, 0, "{}", output.stderr());
    identity_matches(&legacy);
    assert!(output.stdout().contains("~/.config/harness/ssh/th-1"));
    assert!(!temp.path().join(".config/wrapt").exists());
    assert!(!temp.path().join(".config/workplace").exists());
}

#[tokio::test]
async fn an_unchanged_pre_sweep_ssh_config_keeps_renewing_the_workplace_files() {
    // The SSH config written before the rename (`wp`, ~/.config/workplace/ssh) runs
    // `thread ssh-refresh` from its Match exec line; renewal must reach those very files.
    let temp = tempfile::tempdir().unwrap();
    let server = Server::start(Options::default()).await;
    let dir = temp.path().join(".config/workplace/ssh");
    write_identity(&dir, &server.api.ca, -600);
    let before = std::fs::read(dir.join("th-1-cert.pub")).unwrap();
    let (code, output) = run(&["thread", "ssh-refresh", "TH-1"], server.env(temp.path())).await;
    assert_eq!(code, 0, "{}", output.stderr());
    assert_ne!(std::fs::read(dir.join("th-1-cert.pub")).unwrap(), before);
    identity_matches(&dir);
    assert!(
        !temp.path().join(".config/wrapt").exists(),
        "files an existing ssh config points at are not moved"
    );
    let (code, output) = run(
        &["thread", "ssh", "th-1", "--print-config"],
        server.env(temp.path()),
    )
    .await;
    assert_eq!(code, 0, "{}", output.stderr());
    assert!(
        output
            .stdout()
            .contains("IdentityFile ~/.config/workplace/ssh/th-1\n")
    );
}
