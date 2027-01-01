//! The outside console gateway and its development certificate tools.

use clap::{Parser, Subcommand};
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};
use wrapt_config::Loader;
use wrapt_gateway::{GatewayConfig, start, tunnel::Timings};
use wrapt_tunnel_api::{TunnelCa, TunnelIdentity};

#[derive(Parser)]
#[command(name = "wrapt-gateway", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Run the HTTP and mTLS gRPC listeners (default).
    Serve {
        /// Stop when standard input closes. A server that runs this gateway keeps the other end
        /// open, so the gateway cannot outlive it, whatever ends the server.
        #[arg(long)]
        with_parent: bool,
    },
    /// Manage the tunnel certificate authority.
    TunnelCa {
        #[command(subcommand)]
        command: CaCommand,
    },
    /// Issue a thread machine's development tunnel identity.
    TunnelCert {
        #[command(subcommand)]
        command: CertCommand,
    },
}
#[derive(Subcommand)]
enum CaCommand {
    Init {
        #[arg(long)]
        dir: PathBuf,
    },
}
#[derive(Subcommand)]
enum CertCommand {
    Issue {
        #[arg(long)]
        ca_dir: PathBuf,
        #[arg(long)]
        sandbox: String,
        #[arg(long)]
        thread: String,
        #[arg(long)]
        machine: String,
        #[arg(long)]
        out: PathBuf,
    },
}

#[tokio::main(worker_threads = 4)]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command.unwrap_or(Command::Serve { with_parent: false })).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = wrapt_telemetry::init(&wrapt_telemetry::TelemetryConfig::default());
            tracing::error!(%error,"wrapt-gateway failed");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<(), String> {
    match command {
        Command::TunnelCa {
            command: CaCommand::Init { dir },
        } => {
            if dir.join("ca.pem").exists() || dir.join("ca.key").exists() {
                return Err("refusing to overwrite an existing tunnel CA".into());
            }
            TunnelCa::generate(wrapt_gateway::now())
                .and_then(|ca| ca.write_dir(dir))
                .map_err(|error| error.to_string())
        }
        Command::TunnelCert {
            command:
                CertCommand::Issue {
                    ca_dir,
                    sandbox,
                    thread,
                    machine,
                    out,
                },
        } => {
            let ca = TunnelCa::load_dir(ca_dir).map_err(|error| error.to_string())?;
            let identity =
                TunnelIdentity::new(sandbox, thread, machine).map_err(|error| error.to_string())?;
            let cert = ca
                .issue_client(&identity, wrapt_gateway::now())
                .map_err(|error| error.to_string())?;
            std::fs::create_dir_all(&out).map_err(|error| error.to_string())?;
            for file in ["ca.pem", "cert.pem", "key.pem"] {
                if out.join(file).exists() {
                    return Err("refusing to overwrite existing client credentials".into());
                }
            }
            write_new(&out.join("key.pem"), cert.key_pem.as_bytes(), true)?;
            write_new(&out.join("cert.pem"), cert.cert_pem.as_bytes(), false)?;
            write_new(&out.join("ca.pem"), ca.cert_pem().as_bytes(), false)
        }
        Command::Serve { with_parent } => {
            let config = GatewayConfig::load(&Loader::new()).map_err(|error| error.to_string())?;
            wrapt_telemetry::init(&config.telemetry).map_err(|error| error.to_string())?;
            let shutdown = shutdown_signal()?;
            let running = start(config.gateway, Timings::default()).await?;
            tracing::info!(public=%running.public_addr,tunnel=%running.tunnel_addr,"wrapt-gateway listening");
            if with_parent {
                let parent = input_closed()?;
                tokio::select! { () = shutdown => {}, () = parent => {} }
            } else {
                shutdown.await;
            }
            running.shutdown().await;
            Ok(())
        }
    }
}

fn write_new(path: &Path, bytes: &[u8], private: bool) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if private {
            options.mode(0o600);
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut file = options.open(path).map_err(|error| error.to_string())?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| error.to_string())
}

/// Ends when standard input closes. A thread of its own reads it: a read that waits cannot be
/// cancelled, and the runtime would wait for it at the end.
fn input_closed() -> Result<impl std::future::Future<Output = ()>, String> {
    let (closed, gone) = tokio::sync::oneshot::channel::<()>();
    std::thread::Builder::new()
        .name("parent".into())
        .spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            drop(closed);
        })
        .map_err(|error| error.to_string())?;
    Ok(async move {
        let _ = gone.await;
    })
}

fn shutdown_signal() -> Result<impl std::future::Future<Output = ()>, String> {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .map_err(|error| error.to_string())?;
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                .map_err(|error| error.to_string())?;
        Ok(async move {
            tokio::select! { _ = interrupt.recv() => {}, _ = term.recv() => {} }
        })
    }
    #[cfg(not(unix))]
    {
        Ok(async {
            let _ = tokio::signal::ctrl_c().await;
        })
    }
}
