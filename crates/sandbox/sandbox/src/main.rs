//! The `wrapt-sandbox` binary (ADR-0050): development commands for the `local` provider (AG2)
//! and the `control` loop over the `local` or `k8s` provider.

use std::{io::Write, process::ExitCode};

use wrapt_sandbox::{
    cli::{CliError, Command, RunnerCommand, Scope, run, run_control_plane, run_host, run_runner},
    local::BollardDocker,
};

#[tokio::main]
async fn main() -> ExitCode {
    let command = match Command::try_parse_from(std::env::args_os()) {
        Ok(command) => command,
        Err(error) => {
            let output = error.to_string();
            let written = if error.use_stderr() {
                std::io::stderr().write_all(output.as_bytes())
            } else {
                std::io::stdout().write_all(output.as_bytes())
            };
            if written.is_err() {
                return ExitCode::FAILURE;
            }
            return u8::try_from(error.exit_code())
                .map(ExitCode::from)
                .unwrap_or(ExitCode::FAILURE);
        }
    };
    match execute(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "{error}");
            ExitCode::FAILURE
        }
    }
}

async fn execute(command: Command) -> Result<(), CliError> {
    command.validate()?;
    if let Scope::Host { command: host } = &command.command {
        let code = run_host(host, &mut std::io::stdout())?;
        std::process::exit(i32::from(code));
    }
    if let Scope::Home { command: home } = &command.command {
        let code = wrapt_sandbox::home::run_cli(home, &mut std::io::stdout())?;
        std::process::exit(i32::from(code));
    }
    if matches!(
        command.command,
        Scope::Control(_)
            | Scope::Runner {
                command: RunnerCommand::Run(_)
            }
    ) {
        let _ = wrapt_telemetry::init(&wrapt_telemetry::TelemetryConfig {
            service_name: "wrapt-sandbox".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        });
    }
    if matches!(command.command, Scope::Runner { .. }) {
        let code = run_runner(&command, &mut std::io::stdout()).await?;
        std::process::exit(i32::from(code));
    }
    if matches!(command.command, Scope::Control(_)) {
        return run_control_plane(command).await;
    }
    let host = command.docker_host.as_deref().ok_or_else(|| {
        CliError::Request("--docker-host is required; run dev/threads-vm.sh docker-host".into())
    })?;
    let docker = BollardDocker::connect(host).await?;
    run(command, docker, &mut std::io::stdout()).await
}
