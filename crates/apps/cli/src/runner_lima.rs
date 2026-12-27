//! `wrapt runner lima setup` (plan OS4g, ADR-0092, ADR-0117 section 3): a labelled, mount-free Lima
//! VM and a `docker` runner profile that points at its socket.
//!
//! Order: arguments, `limactl --version`, the template, the VM, the checks, the host guard (on
//! every run, before any profile write), then the profile. The VM is created or started, never
//! stopped or deleted, and the sizes of an existing VM are kept.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use serde_json::{Map, json};
use wrapt_lima::{Existing, LimaError, Sizes, Tools, VmOutcome};

use crate::Env;
use crate::exit::CliError;
use crate::http::Client;
use crate::runner_profiles::valid_name;
use crate::runner_setup::{Steps, ensure_profile, valid_ports};

/// `runner lima` subcommands.
#[derive(Debug, Subcommand)]
pub enum LimaCommand {
    /// Create or reuse the Lima VM for Docker threads and add a runner profile for it.
    Setup(LimaSetupArgs),
}

impl LimaCommand {
    /// Whether `--json` was given.
    #[must_use]
    pub fn json(&self) -> bool {
        match self {
            Self::Setup(args) => args.json,
        }
    }
}

/// Options of `runner lima setup`.
#[derive(Debug, Args)]
pub struct LimaSetupArgs {
    /// The Lima instance name.
    #[arg(long, default_value = "harness-threads")]
    pub name: String,
    /// The runner profile name.
    #[arg(long, default_value = "lima")]
    pub profile: String,
    /// CPUs of a new VM.
    #[arg(long, default_value_t = 4)]
    pub cpus: u32,
    /// Memory of a new VM in GiB.
    #[arg(long, default_value_t = 8)]
    pub memory: u32,
    /// Disk of a new VM in GiB.
    #[arg(long, default_value_t = 60)]
    pub disk: u32,
    /// Mac TCP ports the VM may reach (the plane and the threads' direct calls); may be empty.
    #[arg(long, default_value = "8081,8091", allow_hyphen_values = true)]
    pub ports: String,
    /// Use the Sysbox runtime (the VM must already have `sysbox-runc`; nothing is installed).
    #[arg(long)]
    pub sysbox: bool,
    /// Enable the profile (needs `--acknowledge` until the control plane has announced it).
    #[arg(long)]
    pub enable: bool,
    /// With `--enable`: acknowledge that threads of different people share this backend.
    #[arg(long)]
    pub acknowledge: bool,
    /// Print the steps as JSON.
    #[arg(long)]
    pub json: bool,
}

/// A Lima instance name: letters, digits, `_`, `.` and `-`, starting with a letter or digit.
fn valid_vm_name(name: &str) -> Result<&str, CliError> {
    if wrapt_lima::valid_vm_name(name) {
        Ok(name)
    } else {
        Err(CliError::usage(
            "--name is letters, digits, `_`, `.` and `-`, starting with a letter or digit, up to 63 characters",
        ))
    }
}

fn failure(e: &LimaError) -> CliError {
    CliError::failure(e.to_string())
}

/// `<config home>/wrapt/lima`.
fn template_dir(env: &Env) -> Result<PathBuf, CliError> {
    let base = env
        .var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env.var("HOME").map(|h| Path::new(h).join(".config")))
        .ok_or_else(|| {
            CliError::failure("HOME or XDG_CONFIG_HOME is required to store the VM template")
        })?;
    let base = if base.is_absolute() {
        base
    } else {
        std::env::current_dir()
            .map_err(|e| CliError::failure(format!("cannot read the working directory: {e}")))?
            .join(base)
    };
    Ok(base.join("workplace").join("lima"))
}

/// Runs the command.
///
/// # Errors
/// [`CliError`] for a bad argument, a refused check, a failed tool or the server's answer.
pub async fn run(
    command: &LimaCommand,
    env: &Env,
    client: &Client,
    steps: &mut Steps,
) -> Result<(), CliError> {
    let LimaCommand::Setup(args) = command;
    let name = valid_vm_name(&args.name)?;
    let profile = valid_name(&args.profile)?;
    let ports = valid_ports(&args.ports)?;
    if args.acknowledge && !args.enable {
        return Err(CliError::usage("--acknowledge goes with --enable"));
    }
    let tools = Tools::new(env.var("LIMACTL").unwrap_or("limactl"));

    wrapt_lima::check_version(&tools)
        .await
        .map_err(|e| failure(&e))?;

    let (template, written) =
        wrapt_lima::write_template(&template_dir(env)?, name).map_err(|e| failure(&e))?;
    steps.push("template", written.as_str());

    let sizes = Sizes {
        cpus: args.cpus,
        memory_gib: args.memory,
        disk_gib: args.disk,
    };
    let outcome = wrapt_lima::ensure_vm(&tools, name, sizes, &template, Existing::Reuse)
        .await
        .map_err(|e| failure(&e))?;
    match outcome {
        VmOutcome::Created => steps.push("vm", "created+started"),
        other => {
            steps.push("vm", other.as_str());
            steps.push("sizes", "kept");
        }
    }

    wrapt_lima::check_mounts(&tools, name)
        .await
        .map_err(|e| failure(&e))?;
    let socket = wrapt_lima::socket(&tools, name)
        .await
        .map_err(|e| failure(&e))?;

    // The guard goes on every run, before any profile write (ADR-0092, ADR-0117 egress).
    wrapt_lima::apply_guard(&tools, name, ports)
        .await
        .map_err(|e| failure(&e))?;
    steps.push("guard", "applied");

    if args.sysbox {
        wrapt_lima::require_sysbox(&tools, name)
            .await
            .map_err(|e| failure(&e))?;
        steps.push("sysbox", "available");
    }

    let mut config = Map::new();
    config.insert("host".to_owned(), json!(socket));
    if args.sysbox {
        config.insert("runtime".to_owned(), json!("sysbox"));
    }
    let ensured = ensure_profile(
        client,
        profile,
        "docker",
        &config,
        args.enable,
        args.acknowledge,
    )
    .await?;
    steps.push("profile", ensured.profile);
    if let Some(enable) = ensured.enable {
        steps.push("enable", enable);
    }
    steps.next(if args.enable {
        format!("threads can use runner {profile}; make it the default with `wrapt runner set-default {profile}`")
    } else if args.sysbox {
        format!(
            "start the control plane with --runner {profile} so it announces the profile, then `wrapt runner enable {profile}`"
        )
    } else {
        format!(
            "`wrapt runner enable {profile} --acknowledge` (a Docker VM profile is shared by every thread on it)"
        )
    });
    Ok(())
}
