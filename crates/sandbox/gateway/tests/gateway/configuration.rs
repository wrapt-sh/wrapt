#![allow(clippy::unwrap_used)]
use crate::common;

use base64::{Engine, engine::general_purpose::STANDARD};
use std::process::Command;
use wrapt_config::Loader;
use wrapt_gateway::GatewayConfig;
use wrapt_tunnel_api::{TunnelCa, identity_from_cert_der};

#[test]
fn configuration_defaults_environment_and_secret_debug() {
    let loader = Loader::new()
        .dir(concat!(env!("CARGO_MANIFEST_DIR"), "/config"))
        .environment([("WRAPT__GATEWAY__CORE_TOKEN", common::TOKEN)]);
    let cfg = GatewayConfig::load(&loader).unwrap();
    assert_eq!(cfg.gateway.public_listen.to_string(), "127.0.0.1:8090");
    assert_eq!(cfg.gateway.tunnel_listen.to_string(), "127.0.0.1:8091");
    assert!(!format!("{cfg:?}").contains(common::TOKEN));
    assert!(
        !wrapt_config::effective_config(&cfg)
            .to_string()
            .contains(common::TOKEN)
    );
}

#[test]
fn development_refuses_either_non_loopback_listener() {
    for variable in ["PUBLIC_LISTEN", "TUNNEL_LISTEN"] {
        let loader = Loader::new()
            .dir(concat!(env!("CARGO_MANIFEST_DIR"), "/config"))
            .environment([
                (
                    "WRAPT__GATEWAY__CORE_TOKEN".to_owned(),
                    common::TOKEN.to_owned(),
                ),
                (
                    format!("WRAPT__GATEWAY__{variable}"),
                    "0.0.0.0:8090".to_owned(),
                ),
            ]);
        assert!(GatewayConfig::load(&loader).is_err());
    }
}

/// The server supervises a gateway beside the managed local runner with the server's own
/// environment name (LC1): `selfhost` loads, with production's rule that previews are HTTPS.
#[test]
fn selfhost_is_an_environment_with_https_previews() {
    let load = |scheme: &str| {
        GatewayConfig::load(
            &Loader::new()
                .dir(concat!(env!("CARGO_MANIFEST_DIR"), "/config"))
                .environment([
                    ("WRAPT__GATEWAY__CORE_TOKEN", common::TOKEN),
                    ("WRAPT__GATEWAY__ENVIRONMENT", "selfhost"),
                    ("WRAPT__GATEWAY__PREVIEW_SCHEME", scheme),
                ]),
        )
    };
    assert_eq!(load("https").unwrap().gateway.environment, "selfhost");
    assert!(load("http").is_err());
}

#[test]
fn ca_and_certificate_cli_private_keys_and_no_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let ca_dir = dir.path().join("ca");
    let cert_dir = dir.path().join("client");
    let binary = env!("CARGO_BIN_EXE_wrapt-gateway");
    assert!(
        Command::new(binary)
            .args(["tunnel-ca", "init", "--dir"])
            .arg(&ca_dir)
            .status()
            .unwrap()
            .success()
    );
    let original = std::fs::read(ca_dir.join("ca.key")).unwrap();
    assert!(
        !Command::new(binary)
            .args(["tunnel-ca", "init", "--dir"])
            .arg(&ca_dir)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(original, std::fs::read(ca_dir.join("ca.key")).unwrap());
    assert!(
        Command::new(binary)
            .args(["tunnel-cert", "issue", "--ca-dir"])
            .arg(&ca_dir)
            .args([
                "--sandbox",
                "th-1",
                "--thread",
                "TH-1",
                "--machine",
                "machine-1",
                "--out"
            ])
            .arg(&cert_dir)
            .status()
            .unwrap()
            .success()
    );
    let pem = std::fs::read_to_string(cert_dir.join("cert.pem")).unwrap();
    let der = STANDARD
        .decode(
            pem.lines()
                .filter(|line| !line.starts_with('-'))
                .collect::<String>(),
        )
        .unwrap();
    assert_eq!(identity_from_cert_der(&der).unwrap(), common::identity());
    assert_eq!(
        std::fs::read_to_string(cert_dir.join("ca.pem")).unwrap(),
        TunnelCa::load_dir(&ca_dir).unwrap().cert_pem()
    );
    let _ = rustls::crypto::ring::default_provider().install_default();
    tonic::transport::Endpoint::from_static("https://tunnel.sb.wrapt.example")
        .tls_config(tonic::transport::ClientTlsConfig::new().identity(
            tonic::transport::Identity::from_pem(
                pem,
                std::fs::read(cert_dir.join("key.pem")).unwrap(),
            ),
        ))
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [ca_dir.join("ca.key"), cert_dir.join("key.pem")] {
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn binary_default_serve_health_and_sigterm_shutdown() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Stdio};
    use std::time::Duration;
    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let core = common::FakeCore::start().await;
    let dir = tempfile::tempdir().unwrap();
    let ca = TunnelCa::generate(wrapt_gateway::now()).unwrap();
    ca.write_dir(dir.path()).unwrap();
    for args in [vec![], vec!["serve"]] {
        let mut child = OwnedChild(
            Command::new(env!("CARGO_BIN_EXE_wrapt-gateway"))
                .args(args)
                .env_clear()
                .env(
                    "WRAPT_CONFIG_DIR",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/config"),
                )
                .env("WRAPT__GATEWAY__CORE_URL", &core.url)
                .env("WRAPT__GATEWAY__CORE_TOKEN", common::TOKEN)
                .env("WRAPT__GATEWAY__TUNNEL_CA_DIR", dir.path())
                .env("WRAPT__GATEWAY__PUBLIC_LISTEN", "127.0.0.1:0")
                .env("WRAPT__GATEWAY__TUNNEL_LISTEN", "127.0.0.1:0")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let output = child.0.stdout.take().unwrap();
        let line = tokio::time::timeout(
            // Cold execution of a freshly linked binary on the shared Mac has taken about
            // a minute. This bounds process startup, not a gateway latency requirement;
            // HTTP and shutdown polling below retain twenty-second timeouts.
            Duration::from_secs(90),
            tokio::task::spawn_blocking(move || {
                let mut line = String::new();
                BufReader::new(output).read_line(&mut line).unwrap();
                line
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!line.contains(common::TOKEN));
        let log: serde_json::Value = serde_json::from_str(&line).unwrap();
        let addr = log["fields"]["public"].as_str().unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let health: serde_json::Value = client
            .get(format!("http://{addr}/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health, serde_json::json!({"status":"ok","tunnels":0}));
        assert!(
            Command::new("/bin/kill")
                .args(["-TERM", &child.0.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let status = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(status.success());
    }
}

/// A server that runs a gateway of its own holds the other end of the gateway's standard input.
/// When the server ends, also by a crash, the gateway ends with it.
#[tokio::test]
async fn with_parent_stops_when_standard_input_closes() {
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
        time::Duration,
    };
    let core = common::FakeCore::start().await;
    let dir = tempfile::tempdir().unwrap();
    TunnelCa::generate(wrapt_gateway::now())
        .unwrap()
        .write_dir(dir.path())
        .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-gateway"))
        .args(["serve", "--with-parent"])
        .env_clear()
        .env(
            "WRAPT_CONFIG_DIR",
            concat!(env!("CARGO_MANIFEST_DIR"), "/config"),
        )
        .env("WRAPT__GATEWAY__CORE_URL", &core.url)
        .env("WRAPT__GATEWAY__CORE_TOKEN", common::TOKEN)
        .env("WRAPT__GATEWAY__TUNNEL_CA_DIR", dir.path())
        .env("WRAPT__GATEWAY__PUBLIC_LISTEN", "127.0.0.1:0")
        .env("WRAPT__GATEWAY__TUNNEL_LISTEN", "127.0.0.1:0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    // The bound is for the cold start of a freshly linked program, as above.
    let first = tokio::time::timeout(
        Duration::from_secs(90),
        tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            BufReader::new(output).read_line(&mut line).unwrap();
            line
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(first.contains("listening"), "{first}");
    assert!(child.try_wait().unwrap().is_none());

    drop(child.stdin.take());
    let ended = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if ended.is_err() {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    assert!(ended.expect("the gateway outlived its parent").success());
}
