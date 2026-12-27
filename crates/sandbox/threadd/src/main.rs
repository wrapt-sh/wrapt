//! The in-VM daemon entry point. Image compatibility commands remain silent and short-lived.

use clap::Parser;
use std::io::Write;
use std::process::ExitCode;
use wrapt_threadd::cli::{Cli, Command, compatibility};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if compatibility(&args) {
        return ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    if let Command::Relay(settings) = &cli.command {
        return match wrapt_threadd::relay::run(&settings.run_dir) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "wrapt-threadd relay: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let local = match &cli.command {
        Command::ExecAgent(settings) => Some(wrapt_threadd::exec_agent::run(
            &settings.run_dir,
            &settings.ticket,
        )),
        Command::AgentWindow(settings) => Some(wrapt_threadd::agent_window::run(
            &settings.run_dir,
            &mut std::io::stdin().lock(),
            &mut std::io::stdout().lock(),
        )),
        _ => None,
    };
    if let Some(result) = local {
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let _ = writeln!(std::io::stderr(), "wrapt-threadd: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if let Err(error) = wrapt_telemetry::init(&wrapt_telemetry::TelemetryConfig::default()) {
        let _ = wrapt_telemetry::init(&wrapt_telemetry::TelemetryConfig::default());
        tracing::error!(%error, "cannot set up logging");
        return ExitCode::FAILURE;
    }
    let Command::Serve(settings) = cli.command else {
        return ExitCode::FAILURE;
    };
    serve(*settings)
}

#[tokio::main]
async fn serve(settings: wrapt_threadd::Settings) -> ExitCode {
    let running = match wrapt_threadd::serve(settings).await {
        Ok(running) => running,
        Err(error) => {
            tracing::error!(%error, "wrapt-threadd cannot start");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!("wrapt-threadd agent service started");
    shutdown_signal().await;
    running.shutdown().await;
    ExitCode::SUCCESS
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            }
            Err(error) => {
                tracing::error!(%error, "cannot install SIGTERM handler");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
