//! The paired machine's "home" capability (OV4g2 plan D3, D4, D4a): the shared capability
//! checks, the install journal and the root helper `wrapt-sandbox home helper`.
//!
//! Everything reads fixed absolute paths in production and a [`HomeEnv`] in tests; every program
//! runs through `std::process::Command` with a fixed argv and a cleared environment.
//!
//! Public surface for the runner agent: [`checks::home_capability`], [`journal`] (the
//! [`journal::InstallRecord`], its paths and [`journal::status_of`]) and [`identity`].

use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use clap::{Args, Subcommand};

use crate::cli::CliError;

pub mod checks;
pub mod helper;
pub mod identity;
pub mod journal;
pub mod programs;

pub use checks::{check_machine, home_capability};
pub use helper::run_helper;
pub use identity::{MachineIdentity, load_identity};

/// The Compose project of the stack the helper creates. The helper names no other project.
pub const PROJECT: &str = "wrapt-home";
/// Where the helper looks for the stack's answer.
pub const HEALTH_URL: &str = "http://127.0.0.1:8080/api/health/ready";
/// How long an install may stay unfinished before it ends `failed` (`interrupted`), in seconds.
pub const INTERRUPTED_AFTER_SECS: i64 = 30 * 60;

/// `wrapt-sandbox home …`.
#[derive(Clone, Debug, Subcommand)]
pub enum HomeCommand {
    /// The root helper of a machine installed with `--home`: reads the install requests the
    /// runner agent left in the spool, verifies each grant again, runs the install or the
    /// removal and keeps the journal. Runs as root from `wrapt-home.service`.
    Helper(HelperArgs),
}

/// `home helper`.
#[derive(Clone, Debug, Args)]
pub struct HelperArgs {
    /// The runner agent's state directory (its pairing and keys are read, never written).
    #[arg(long, value_name = "DIR", default_value = "/var/lib/wrapt-runner")]
    pub state_dir: PathBuf,
    /// The spool the agent writes requests to.
    #[arg(
        long,
        value_name = "DIR",
        default_value = "/var/lib/wrapt-runner/home-request"
    )]
    pub spool: PathBuf,
    /// The helper's own directory: journal, the extracted `wrapt` program and the stack home.
    #[arg(long, value_name = "DIR", default_value = "/var/lib/wrapt-home")]
    pub home: PathBuf,
}

/// Every path and setting the checks and the helper use.
#[derive(Clone, Debug)]
pub struct HomeEnv {
    /// `/usr/bin/docker`.
    pub docker: PathBuf,
    /// `/usr/sbin/ufw`.
    pub ufw: PathBuf,
    /// `/proc/net/tcp` and `/proc/net/tcp6`.
    pub proc_tcp: Vec<PathBuf>,
    /// `/etc/os-release`.
    pub os_release: PathBuf,
    /// `/etc/wrapt/home.conf`.
    pub home_conf: PathBuf,
    /// `/etc/systemd/system/wrapt-home.path`.
    pub unit_path: PathBuf,
    /// `/etc/systemd/system/wrapt-home.service`.
    pub unit_service: PathBuf,
    /// `/etc/wrapt/setup-token.sha256` (0600).
    pub setup_token_file: PathBuf,
    /// The agent's state directory.
    pub state: PathBuf,
    /// The spool.
    pub spool: PathBuf,
    /// `/var/lib/wrapt-home`.
    pub home: PathBuf,
    /// Where the stack's readiness is asked.
    pub health_url: String,
    /// How many times the readiness is asked.
    pub health_attempts: u32,
    /// The wait between two asks.
    pub health_interval: Duration,
}

impl HomeEnv {
    /// The production paths around the given state directory, spool and home.
    #[must_use]
    pub fn production(state: &Path, spool: &Path, home: &Path) -> Self {
        Self {
            docker: PathBuf::from("/usr/bin/docker"),
            ufw: PathBuf::from("/usr/sbin/ufw"),
            proc_tcp: vec![
                PathBuf::from("/proc/net/tcp"),
                PathBuf::from("/proc/net/tcp6"),
            ],
            os_release: PathBuf::from("/etc/os-release"),
            home_conf: PathBuf::from("/etc/wrapt/home.conf"),
            unit_path: PathBuf::from("/etc/systemd/system/wrapt-home.path"),
            unit_service: PathBuf::from("/etc/systemd/system/wrapt-home.service"),
            setup_token_file: PathBuf::from("/etc/wrapt/setup-token.sha256"),
            state: state.to_owned(),
            spool: spool.to_owned(),
            home: home.to_owned(),
            health_url: HEALTH_URL.to_owned(),
            health_attempts: 90,
            health_interval: Duration::from_secs(2),
        }
    }

    /// The extracted `wrapt` program.
    #[must_use]
    pub fn wrapt_bin(&self) -> PathBuf {
        self.home.join("bin").join("wrapt")
    }

    /// The stack home (`WRAPT_SERVER_HOME`).
    #[must_use]
    pub fn stack_home(&self) -> PathBuf {
        self.home.join("server")
    }
}

/// `home …`: runs the helper once and prints one line per install it touched.
///
/// # Errors
/// [`CliError::Request`] when the journal cannot be written.
pub fn run_cli(command: &HomeCommand, out: &mut dyn Write) -> Result<u8, CliError> {
    let HomeCommand::Helper(args) = command;
    let env = HomeEnv::production(&args.state_dir, &args.spool, &args.home);
    let now = unix_now();
    run_helper(&env, now).map_err(|e| CliError::Request(format!("the home helper failed: {e}")))?;
    for record in journal::list_records(&env.home) {
        writeln!(out, "{} {:?}", record.grant, record.state)
            .map_err(|e| CliError::Request(e.to_string()))?;
    }
    Ok(0)
}

#[allow(clippy::disallowed_methods)]
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
