//! `wrapt runner ...`: tools for runner authors (ADR-0117, OS4e). `conformance` starts a runner
//! process, speaks `runner.v1` to it and runs the provider contract suite through the protocol.
//! `conformance` and `serve-fake` work offline: no server, no login, and so do `test`, `doctor`
//! and `host doctor`, which run the sibling `wrapt-sandbox` binary. The registry commands
//! (OS4b) live in `runner_profiles`.
//!
//! Exit codes are the conformance table, not the API table of ADR-0012: 0 every case passed or
//! was skipped by a declared-absent capability, 1 a case failed or the runner could not be
//! started, 2 the suite was incomplete (the runner offers no conformance probes), also the code
//! of a usage error.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde_json::Value;
use wrapt_plugin_sdk::manifest;
use wrapt_runner_sdk::{
    FakeProvider, FakeState,
    contract::{CaseOutcome, CaseResult, run_suite},
    host::{HostConfig, check_declared},
    process_wrapt::ProcessWrapt,
    provider::SandboxProvider as _,
    serve::serve_stdio,
    suite::Report,
};

use crate::Io;
use crate::cli::{
    RunnerAddArgs, RunnerEnableArgs, RunnerListArgs, RunnerNameArgs, RunnerSecretDeleteArgs,
    RunnerSecretListArgs, RunnerSecretSetArgs, RunnerSetDefaultArgs,
};

/// How long one call to the runner may take before the case fails.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// `runner` subcommands. One variant per subcommand: the registry commands of OS4b join here.
#[derive(Debug, Subcommand)]
pub enum RunnerCommand {
    /// Run the conformance suite against a runner process (nothing here needs a server).
    Conformance(ConformanceArgs),
    /// Serve the in-memory fake over `runner.v1` on stdio: the reference runner and the
    /// self-test target of `conformance`.
    #[command(hide = true)]
    ServeFake,
    /// List the runner profiles and the instance default (admins only).
    List(RunnerListArgs),
    /// Show one profile (admins only).
    Show(RunnerNameArgs),
    /// Add a profile, created disabled unless `--enable`. A secret is only ever a reference
    /// (`--secret-ref name=env:NAME` or `name=file:NAME`) the control plane resolves itself.
    Add(RunnerAddArgs),
    /// Allow new starts on a profile (administrators). A shared profile needs `--acknowledge`.
    Enable(RunnerEnableArgs),
    /// Stop new starts on a profile; sandboxes already on it keep being served (administrators).
    Disable(RunnerNameArgs),
    /// Choose the instance default, or with `--project` a project's default (administrators).
    SetDefault(RunnerSetDefaultArgs),
    /// Values the control plane holds for profiles (`store:NAME` references), administrators only.
    #[command(subcommand)]
    Secret(RunnerSecretCommand),
    /// The host-worktree runner's tools (offline).
    #[command(subcommand)]
    Host(HostCommand),
    /// Reach a profile's backend through the control plane's code and report what it finds:
    /// references, reachability, identity and capabilities. Creates nothing unless
    /// `--lifecycle`. Exit 1 when a step failed. Runs the `wrapt-sandbox` binary on the
    /// machine that holds the profile's credentials.
    Test(TestArgs),
    /// Check this machine's prerequisites for every runner kind it serves: the core token, the
    /// secrets directory, Docker, Kubernetes and (when configured) the host runner. Exit 1 when
    /// something is missing. Runs the `wrapt-sandbox` binary.
    Doctor(RunnerDoctorArgs),
    /// Set up a Lima VM for Docker threads and its runner profile (administrators).
    #[command(subcommand)]
    Lima(crate::runner_lima::LimaCommand),
    /// Set up a remote Docker host over SSH and its runner profile (administrators).
    #[command(subcommand)]
    Remote(crate::runner_remote::RemoteCommand),
}

/// `runner secret` subcommands. A value is only ever read from stdin or a file and is never
/// printed.
#[derive(Debug, Subcommand)]
pub enum RunnerSecretCommand {
    /// Store or replace a value, read from stdin or `--value-file` (never an argument).
    Set(RunnerSecretSetArgs),
    /// List the names a profile has, never the values.
    List(RunnerSecretListArgs),
    /// Delete a value.
    Delete(RunnerSecretDeleteArgs),
}

/// Options of `runner test`.
#[derive(Debug, Args)]
pub struct TestArgs {
    /// The profile name; `default` is the profile the control plane's own flags build.
    pub name: String,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
    /// Also claim, attach, detach, terminate and delete a probe machine and workspace, then
    /// check that nothing of it remains.
    #[arg(long)]
    pub lifecycle: bool,
}

/// Options of `runner doctor`.
#[derive(Debug, Args)]
pub struct RunnerDoctorArgs {
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
    /// The server configuration file whose `[runners.host]` section is checked (default:
    /// `$WRAPT_CONFIG_DIR/selfhost.toml`, then `default.toml`).
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// A profile to check; repeat for several. Without it the control plane's own settings
    /// decide.
    #[arg(long = "runner", value_name = "NAME")]
    pub runner: Vec<String>,
}

/// `runner host` subcommands.
#[derive(Debug, Subcommand)]
pub enum HostCommand {
    /// Report what the host runner would refuse on this machine and why: the seven
    /// prohibitions of ADR-0117 section 4, the OS accounts, the run root, the memory-backed
    /// runtime volume, container sockets and tools. Creates nothing. Exit 0 when nothing
    /// would be refused, 1 otherwise. It runs the `wrapt-sandbox` binary (next to `wrapt`, on
    /// `PATH`, or named by `WRAPT_SANDBOX_BIN`).
    Doctor(DoctorArgs),
}

/// Options of `runner host doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
    /// The server configuration file whose `[runners.host]` section is checked (default:
    /// `$WRAPT_CONFIG_DIR/selfhost.toml`, then `default.toml`).
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
}

/// Options of `runner conformance`.
#[derive(Debug, Args)]
pub struct ConformanceArgs {
    /// The runner executable.
    #[arg(required_unless_present = "manifest", conflicts_with = "manifest")]
    pub binary: Option<PathBuf>,
    /// An argument for the runner; repeat for several.
    #[arg(long = "arg", conflicts_with = "manifest", allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// A JSON file passed to the runner as the `config` of `initialize`.
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// A `wrapt-plugin.json` with a `runner` table: the binary and arguments come from it
    /// (the binary relative to the manifest's directory) and its declared `capabilities` are
    /// checked against what the runner reports.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<PathBuf>,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// Runs a `runner` command and returns the process exit code.
pub async fn run(command: &RunnerCommand, io: &mut Io) -> u8 {
    match command {
        RunnerCommand::Conformance(args) => match conformance(args, io).await {
            Ok(code) => code,
            Err(line) => {
                let _ = writeln!(io.err, "wrapt runner conformance: {}", one_line(&line));
                1
            }
        },
        RunnerCommand::ServeFake => serve_fake().await,
        RunnerCommand::Host(HostCommand::Doctor(args)) => host_doctor(args, io),
        RunnerCommand::Test(args) => runner_test(args, io),
        RunnerCommand::Doctor(args) => runner_doctor(args, io),
        // The registry commands go through the authenticated path (`runner_profiles`).
        _ => {
            let _ = writeln!(io.err, "wrapt runner: this command needs a server");
            1
        }
    }
}

/// The `wrapt-sandbox` binary: `WRAPT_SANDBOX_BIN`, else next to this executable, else
/// on `PATH`.
fn sandbox_binary() -> Option<PathBuf> {
    if let Some(path) = sandbox_binary_override(|n| std::env::var_os(n)) {
        return path.is_file().then_some(path);
    }
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("wrapt-sandbox")))
        .filter(|p| p.is_file());
    sibling.or_else(|| {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|d| d.join("wrapt-sandbox"))
                .find(|p| p.is_file())
        })
    })
}

/// The explicit sandbox binary path from `get`, the environment reader: `WRAPT_SANDBOX_BIN`
/// or an older or newer spelling of it, newest first (ADR-0124).
#[doc(hidden)]
pub fn sandbox_binary_override(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    wrapt_core::legacy_env::lookup("WRAPT_SANDBOX_BIN", get).map(PathBuf::from)
}

/// Whether `name` is a profile name; the same rule as the core's and the sandbox binary's.
fn valid_profile_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The check logic lives in the sandbox crate, which `wrapt` may not link (ADR-0002); this runs the
/// sandbox binary with `args` and relays its output and exit code. `label` names the command in
/// a one-line error.
fn run_sandbox(label: &str, args: &[std::ffi::OsString], io: &mut Io) -> u8 {
    let Some(binary) = sandbox_binary() else {
        let _ = writeln!(
            io.err,
            "wrapt runner {label}: cannot find the wrapt-sandbox binary (put it next to wrapt or on PATH, or set WRAPT_SANDBOX_BIN)"
        );
        return 1;
    };
    match std::process::Command::new(binary).args(args).output() {
        Ok(output) => {
            let _ = io.out.write_all(&output.stdout);
            let _ = io.err.write_all(&output.stderr);
            // A signal or a missing code is a failure, never a pass.
            output
                .status
                .code()
                .and_then(|c| u8::try_from(c).ok())
                .unwrap_or(1)
        }
        Err(e) => {
            let _ = writeln!(
                io.err,
                "wrapt runner {label}: cannot run wrapt-sandbox: {}",
                one_line(&e.to_string())
            );
            1
        }
    }
}

/// The host section only: the same code as the host section of `runner doctor`.
fn host_doctor(args: &DoctorArgs, io: &mut Io) -> u8 {
    let mut command: Vec<std::ffi::OsString> = vec!["host".into(), "doctor".into()];
    if args.json {
        command.push("--json".into());
    }
    if let Some(config) = &args.config {
        command.push("--config".into());
        command.push(config.into());
    }
    run_sandbox("host doctor", &command, io)
}

fn refuse_name(label: &str, name: &str, io: &mut Io) -> u8 {
    let _ = writeln!(
        io.err,
        "wrapt runner {label}: {:?} is not a valid profile name (lowercase letters, digits and '-', starting with a letter, up to 40 characters)",
        one_line(name)
    );
    2
}

fn runner_test(args: &TestArgs, io: &mut Io) -> u8 {
    if !valid_profile_name(&args.name) {
        return refuse_name("test", &args.name, io);
    }
    let mut command: Vec<std::ffi::OsString> =
        vec!["runner".into(), "test".into(), (&args.name).into()];
    if args.json {
        command.push("--json".into());
    }
    if args.lifecycle {
        command.push("--lifecycle".into());
    }
    run_sandbox("test", &command, io)
}

fn runner_doctor(args: &RunnerDoctorArgs, io: &mut Io) -> u8 {
    if let Some(bad) = args.runner.iter().find(|n| !valid_profile_name(n.trim())) {
        return refuse_name("doctor", bad, io);
    }
    let mut command: Vec<std::ffi::OsString> = vec!["runner".into(), "doctor".into()];
    if args.json {
        command.push("--json".into());
    }
    if let Some(config) = &args.config {
        command.push("--config".into());
        command.push(config.into());
    }
    for name in &args.runner {
        command.push("--runner".into());
        command.push(name.into());
    }
    run_sandbox("doctor", &command, io)
}

async fn serve_fake() -> u8 {
    // Every instance shares one backend, like a real runner restarted on the same resources.
    let state = Arc::new(FakeState::default());
    let factory = move |_: &_| Ok(FakeProvider::with_state(Arc::clone(&state)));
    u8::from(serve_stdio(factory).await.is_err())
}

/// What to start and what to compare it with.
struct Target {
    config: HostConfig,
    declared: Option<Value>,
}

fn resolve(args: &ConformanceArgs) -> Result<Target, String> {
    let config_value = match &args.config {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read --config {}: {e}", path.display()))?;
            serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("--config {} is not JSON: {e}", path.display()))?
        }
        None => serde_json::json!({}),
    };
    let (binary, extra, declared) = match &args.manifest {
        Some(path) => {
            let parsed = manifest::read(path).map_err(|e| e.to_string())?;
            let runner = parsed
                .runner
                .ok_or_else(|| format!("{} declares no `runner` table", path.display()))?;
            let dir = path.parent().unwrap_or_else(|| Path::new("."));
            (dir.join(&runner.binary), runner.args, runner.capabilities)
        }
        None => {
            let binary = args
                .binary
                .clone()
                .ok_or_else(|| "a runner binary or --manifest is required".to_owned())?;
            (binary, args.args.clone(), None)
        }
    };
    if !binary.is_file() {
        return Err(format!(
            "cannot start the runner: {} is not an executable file",
            binary.display()
        ));
    }
    Ok(Target {
        config: HostConfig::new(binary)
            .args(extra)
            .config(config_value)
            .request_timeout(CALL_TIMEOUT),
        declared,
    })
}

async fn conformance(args: &ConformanceArgs, io: &mut Io) -> Result<u8, String> {
    let target = resolve(args)?;
    let wrapt = ProcessWrapt::spawn(target.config)
        .await
        .map_err(|e| e.to_string())?;
    let mut report = run_suite(&wrapt).await;
    if let Some(declared) = &target.declared {
        let live = wrapt.runner().capabilities();
        let outcome = match check_declared(&live, declared) {
            Ok(()) => CaseOutcome::Pass,
            Err(mismatch) => CaseOutcome::Fail(mismatch),
        };
        let mut cases = report.cases().to_vec();
        cases.push(CaseResult::new("manifest_capabilities_match", outcome));
        report = Report::from_cases(cases);
    }
    let rendered = if args.json {
        let mut text = serde_json::to_string_pretty(&report.to_json()).unwrap_or_default();
        text.push('\n');
        text
    } else {
        report.to_text()
    };
    io.out
        .write_all(rendered.as_bytes())
        .map_err(|e| format!("cannot write the report: {e}"))?;
    Ok(u8::try_from(report.exit_code()).unwrap_or(1))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
