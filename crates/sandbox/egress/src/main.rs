//! `wrapt-egress`: the egress container's entry point.

use std::process::ExitCode;

use wrapt_config::{Loader, effective_config};
use wrapt_egress::{Deps, EgressConfig, start};

#[tokio::main]
async fn main() -> ExitCode {
    let config = match EgressConfig::load(&Loader::new()) {
        Ok(c) => c,
        Err(error) => {
            // Logging is not configured yet; a startup failure goes to the process's stderr
            // through the panic-free exit path below.
            let _ = wrapt_telemetry::init(&wrapt_telemetry::TelemetryConfig::default());
            tracing::error!(%error, "invalid egress configuration");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = wrapt_telemetry::init(&config.telemetry) {
        let _ = wrapt_telemetry::init(&wrapt_telemetry::TelemetryConfig::default());
        tracing::error!(%error, "cannot set up logging");
        return ExitCode::FAILURE;
    }
    tracing::info!(config = %effective_config(&config), "wrapt-egress starting");
    let running = match start(config.egress, Deps::production()).await {
        Ok(r) => r,
        Err(error) => {
            tracing::error!(%error, "wrapt-egress cannot start");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(proxy = %running.proxy_addr, inject = %running.inject_addr, "wrapt-egress listening");
    let _ = tokio::signal::ctrl_c().await;
    running.shutdown().await;
    ExitCode::SUCCESS
}
