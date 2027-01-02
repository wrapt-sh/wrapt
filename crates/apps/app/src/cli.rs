//! The command lines of `wrapt-server` and `wrapt-worker` and what they do (plan C4).
//!
//! The binaries are one line each: [`server_main`] and [`worker_main`] parse the arguments,
//! build the environment map, load the configuration, start telemetry and the app, and turn
//! SIGINT and SIGTERM into one [`CancellationToken`]. Errors end the process with a one-line
//! message and a non-zero exit code; no message carries a secret.

// The command line prints its own results and errors.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::fmt::Display;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use tokio_util::sync::CancellationToken;
use wrapt_config::Loader;
use wrapt_identity::{IdentityError, NewCliAdmin, SetupError};

use crate::config::AppConfig;
use crate::seed::Dataset;
use crate::supervise::{Task, supervise};
use crate::worker::{self, WorkerOptions};
use crate::{App, Overrides, ProcessRole, build_with, env, http, migrate, seed};

/// The datasets `seed` accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DatasetArg {
    /// Maya and Tom.
    Sample,
    /// The demo records of every enabled module (any environment; creates no users).
    Demo,
}

impl From<DatasetArg> for Dataset {
    fn from(arg: DatasetArg) -> Self {
        match arg {
            DatasetArg::Sample => Self::Sample,
            DatasetArg::Demo => Self::Demo,
        }
    }
}

/// `seed [--dataset sample]`.
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct SeedArgs {
    /// What to seed.
    #[arg(long, value_enum, default_value = "sample")]
    pub dataset: DatasetArg,
}

/// `service-accounts create|list|revoke` (AG3 plan D7).
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum ServiceAccountsCommand {
    /// Create an account and print its token once.
    Create {
        /// The account's name, unique among live accounts.
        #[arg(long)]
        name: String,
        /// A scope the account holds, such as `sandbox:admin`; repeat for several.
        #[arg(long, required = true)]
        scope: Vec<String>,
        /// Days until the token expires; 365 (also the most) when absent.
        #[arg(long)]
        expires_in_days: Option<u16>,
    },
    /// List the live accounts (never a token).
    List,
    /// Revoke an account and its tokens.
    Revoke {
        /// The account's id.
        id: uuid::Uuid,
    },
}

/// The version of the server and the worker: the release they were built for, else the crate's.
const VERSION: &str =
    wrapt_core::program_version(option_env!("WRAPT_RELEASE"), env!("CARGO_PKG_VERSION"));

/// `wrapt-worker`.
#[derive(Debug, Parser, PartialEq, Eq)]
#[command(name = "wrapt-worker", version = VERSION, about = "The Wrapt worker")]
pub struct WorkerCli {
    /// What to do; `run` when absent.
    #[command(subcommand)]
    pub command: Option<WorkerCommand>,
}

/// The worker's subcommands.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum WorkerCommand {
    /// Run the worker (the default).
    Run {
        /// Serve only these queues (comma-separated); overrides `[worker] queues`. Default: all.
        #[arg(long, value_delimiter = ',')]
        queues: Vec<String>,
    },
    /// Seed the fixture people and the modules' sample data (development only).
    Seed(SeedArgs),
}

impl WorkerCli {
    /// The command to run, with the default filled in.
    #[must_use]
    pub fn command(self) -> WorkerCommand {
        self.command
            .unwrap_or(WorkerCommand::Run { queues: Vec::new() })
    }
}

/// `wrapt-server`.
#[derive(Debug, Parser, PartialEq, Eq)]
#[command(name = "wrapt-server", version = VERSION, about = "The Wrapt server")]
pub struct ServerCli {
    /// What to do; `serve` when absent.
    #[command(subcommand)]
    pub command: Option<ServerCommand>,
}

/// `admin create|reset-password` (OS6c, ADR-0120 section 2): the operator's recovery and headless
/// setup commands. Each prints a one-time link and writes an `admin_cli.*` audit event.
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum AdminCommand {
    /// Create an admin and print a one-day link to choose a password.
    Create {
        /// The new admin's email address.
        #[arg(long)]
        email: String,
        /// The display name; the part of the address before the `@` when absent.
        #[arg(long)]
        name: Option<String>,
        /// Create an admin although one already exists.
        #[arg(long)]
        force_additional: bool,
        /// Mark instance setup complete in the same step (headless installs).
        #[arg(long)]
        complete_setup: bool,
        /// Turn password sign-in on when it is off (an audited step).
        #[arg(long)]
        enable_password: bool,
    },
    /// Print a one-day link to choose a new password.
    ResetPassword {
        /// The person's email address.
        #[arg(long)]
        email: String,
        /// Turn password sign-in on when it is off (an audited step).
        #[arg(long)]
        enable_password: bool,
    },
}

/// `fixtures load <file>`.
#[derive(Debug, Clone, Subcommand, PartialEq, Eq)]
pub enum FixturesCommand {
    /// Create the people in a fixture file (such as `fixtures/people.json`) with their passwords.
    Load {
        /// The fixture file, a JSON array of people.
        file: std::path::PathBuf,
    },
}

/// The server's subcommands.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum ServerCommand {
    /// Serve (the default).
    Serve {
        /// Also run the worker's tasks in this process.
        #[arg(long)]
        with_worker: bool,
    },
    /// Migrate the database, grant the platform roles and sync the jobs definitions.
    Migrate {
        /// The jobs generation; default `[release] generation`, else the Unix time.
        #[arg(long)]
        generation: Option<u64>,
    },
    /// Seed the fixture people and the modules' sample data (development only).
    Seed(SeedArgs),
    /// Load committed fixtures (development only; refuses the shared `harness` database).
    Fixtures {
        /// What to do.
        #[command(subcommand)]
        command: FixturesCommand,
    },
    /// Print the server's OpenAPI document. Needs no configuration, environment or database.
    Openapi,
    /// Print the event catalog (every type and version with its JSON Schema) as JSON. Needs no
    /// configuration, environment or database.
    Events,
    /// Print the official marketplace this build has: its address and its keys. The release compares
    /// it with the file in the repository. Needs no configuration, environment or database.
    OfficialMarketplace,
    /// Announce this build's release to clients on other releases (GO1 runs it after the SPA is published).
    AnnounceRelease,
    /// Manage service accounts (the egress tier's credential).
    ServiceAccounts {
        /// What to do.
        #[command(subcommand)]
        command: ServiceAccountsCommand,
    },
    /// Print a new one-time setup link while instance setup is pending and no admin exists.
    SetupToken {
        /// Burn the earlier links first.
        #[arg(long)]
        rotate: bool,
    },
    /// Create or recover an admin from the host (the operator is the authority).
    Admin {
        /// What to do.
        #[command(subcommand)]
        command: AdminCommand,
    },
    /// Console gateway administration.
    Console {
        /// Console operation.
        #[command(subcommand)]
        command: ConsoleCommand,
    },
    /// Privacy service operations.
    Privacy {
        /// What to do.
        #[command(subcommand)]
        command: PrivacyCommand,
    },
    /// Queue a test email; a running worker delivers it.
    SendTestEmail {
        /// The recipient's email address.
        #[arg(long)]
        to: String,
    },
    /// Moving Wrapt to another server (OV4f): the target host's commands.
    Move {
        /// What to do.
        #[command(subcommand)]
        command: MoveCommand,
    },
}

/// `move …`: what the operator of a move's host does (plan D11). They run in every instance mode.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum MoveCommand {
    /// On a target: discard a copy that is not committed and make this server a fresh instance
    /// again. A later commit from the old server is answered `discarded`.
    Discard,
    /// On a target: commit a ready copy when the old server's own public answer says it moved
    /// here. Refused when the old server still serves.
    Accept {
        /// The old server is gone for good: commit without asking it.
        #[arg(long)]
        source_gone: bool,
    },
    /// On a computer that moved: delete the copy of Wrapt kept here now, instead of after 30
    /// days. Refused before the new server confirmed the move unless `--without-confirmation`.
    DeleteFallback {
        /// Delete the copy although the new server never confirmed the move.
        #[arg(long)]
        without_confirmation: bool,
    },
    /// On a computer that moved: take Wrapt back. Needs the new server's own answer that it never
    /// served; refused after it confirmed the move.
    Reopen {
        /// The new server was destroyed before it served anyone and cannot answer: reopen
        /// anyway. Your statement is recorded in the audit log and the erasure ledger is
        /// replayed first.
        #[arg(long)]
        target_never_served: bool,
    },
    /// On a new server that waits for the computer that created it: print the fingerprint that
    /// computer asks for before it connects (a server on the home network, ADR-0125 R1). Needs
    /// no database and changes nothing.
    Fingerprint,
    /// Internal: finishes a restore against the restored database (plan D6 step 8).
    #[command(hide = true)]
    RestoreFinish {
        /// The receive being finished.
        #[arg(long)]
        receive: uuid::Uuid,
    },
}

/// Privacy service operations (ADR-0019).
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum PrivacyCommand {
    /// After a database restore, before traffic: load every tombstone from the ledger and re-apply
    /// each erasure the restored database lacks. Prints the report as JSON; exits non-zero when a
    /// task failed.
    RestoreTombstones,
}

/// Console administration commands.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum ConsoleCommand {
    /// Manage the OpenSSH user certificate authority.
    SshCa {
        /// CA operation.
        #[command(subcommand)]
        command: SshCaCommand,
    },
}

/// OpenSSH CA operations.
#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum SshCaCommand {
    /// Print a new Ed25519 private CA key and its public key, without loading configuration.
    Generate,
}

impl ServerCli {
    /// The command to run, with the default filled in.
    #[must_use]
    pub fn command(self) -> ServerCommand {
        self.command
            .unwrap_or(ServerCommand::Serve { with_worker: false })
    }
}

/// `wrapt-worker`'s `main`.
pub async fn worker_main() -> ExitCode {
    let cli = WorkerCli::parse();
    finish(run_worker(cli.command()).await)
}

/// `wrapt-server`'s `main`.
pub async fn server_main() -> ExitCode {
    let cli = ServerCli::parse();
    finish(run_server(cli.command()).await)
}

/// Why a command did not finish: a failure (exit code 1) or a refusal because of the instance
/// mode (exit code 2, plan D8).
#[derive(Debug)]
pub struct CliError {
    message: String,
    code: u8,
}

impl CliError {
    /// A command that is refused in this instance mode.
    #[must_use]
    pub fn refused(message: String) -> Self {
        Self { message, code: 2 }
    }
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self { message, code: 1 }
    }
}

impl Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn finish(result: Result<(), CliError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {}", one_line(&error));
            ExitCode::from(error.code)
        }
    }
}

/// An error's text on one line.
fn one_line(error: &impl Display) -> String {
    error
        .to_string()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

async fn run_worker(command: WorkerCommand) -> Result<(), CliError> {
    let name = match &command {
        WorkerCommand::Run { .. } => "wrapt-worker",
        WorkerCommand::Seed(_) => "wrapt-worker seed",
    };
    let app = start_app(ProcessRole::Worker, name).await?;
    Ok(run_worker_command(app, command).await?)
}

async fn run_worker_command(app: App, command: WorkerCommand) -> Result<(), String> {
    match command {
        WorkerCommand::Seed(args) => seed::run(&app, args.dataset.into())
            .await
            .map_err(|e| e.to_string()),
        WorkerCommand::Run { queues } => {
            let queues = if queues.is_empty() {
                app.worker.queues.clone()
            } else {
                queues
            };
            let served: Vec<&str> = queues.iter().map(String::as_str).collect();
            app.startup_checks(Some(&served))
                .await
                .map_err(|e| e.to_string())?;
            let options = WorkerOptions {
                queues: queues.clone(),
                ..WorkerOptions::default()
            };
            worker::run(&app, options, shutdown_token())
                .await
                .map_err(|e| e.to_string())
        }
    }
}

async fn run_server(command: ServerCommand) -> Result<(), CliError> {
    match command {
        ServerCommand::Move { command } => return run_move(command).await,
        ServerCommand::Serve { with_worker } => return run_serve(with_worker).await,
        _ => {}
    }
    let name = command_name(&command);
    if matches!(
        command,
        ServerCommand::Console { .. }
            | ServerCommand::Events
            | ServerCommand::Openapi
            | ServerCommand::OfficialMarketplace
    ) {
        return Ok(run_static_command(command).await?);
    }
    let app = start_app(ProcessRole::Server, name).await?;
    Ok(run_app_command(app, command).await?)
}

/// The commands that need no configuration, environment or database.
async fn run_static_command(command: ServerCommand) -> Result<(), String> {
    if matches!(command, ServerCommand::Console { .. }) {
        let ca = wrapt_console::generate_ssh_ca().map_err(|e| e.to_string())?;
        eprintln!(
            "Store the private key in WRAPT__CONSOLE__SSH__CA_KEY through the secret environment layer; keep it private. The final line is the public CA key."
        );
        print!("{}", ca.private_key);
        println!("{}", ca.public_key);
        return Ok(());
    }

    if matches!(command, ServerCommand::OfficialMarketplace) {
        print!("{}", wrapt_plugins::OFFICIAL_MARKETPLACE);
        return Ok(());
    }

    if matches!(command, ServerCommand::Events) {
        // As `openapi`: from code alone (CI's `cargo xtask events --check`).
        let catalog = crate::events::static_catalog()
            .await
            .map_err(|e| e.to_string())?;
        print!("{}", crate::events::to_json(&catalog));
        return Ok(());
    }
    if matches!(command, ServerCommand::Openapi) {
        // Before `start`: the document comes from code alone, so this works with no
        // configuration files, no environment and no database (CI's `cargo xtask openapi
        // --check`).
        let doc = http::static_document().await.map_err(|e| e.to_string())?;
        print!("{}", wrapt_http::openapi::to_json(&doc));
        return Ok(());
    }
    Ok(())
}

async fn run_app_command(app: App, command: ServerCommand) -> Result<(), String> {
    match command {
        ServerCommand::Openapi
        | ServerCommand::OfficialMarketplace
        | ServerCommand::Events
        | ServerCommand::Console { .. }
        | ServerCommand::Move { .. } => Ok(()),
        ServerCommand::Fixtures {
            command: FixturesCommand::Load { file },
        } => {
            let count = seed::load_fixtures(&app, &file)
                .await
                .map_err(|e| e.to_string())?;
            println!("loaded {count} fixture people from {}", file.display());
            Ok(())
        }
        ServerCommand::Seed(args) => seed::run(&app, args.dataset.into())
            .await
            .map_err(|e| e.to_string()),
        ServerCommand::ServiceAccounts { command } => {
            for line in run_service_accounts(&app, command).await? {
                println!("{line}");
            }
            Ok(())
        }
        ServerCommand::SetupToken { rotate } => {
            for line in run_setup_token(&app, rotate).await? {
                println!("{line}");
            }
            Ok(())
        }
        ServerCommand::Admin { command } => {
            for line in run_admin(&app, command).await? {
                println!("{line}");
            }
            Ok(())
        }
        ServerCommand::Privacy { command } => {
            let report = run_privacy(&app, command).await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            match report.failure_message() {
                Some(message) => Err(message),
                None => Ok(()),
            }
        }
        ServerCommand::SendTestEmail { to } => {
            let id = crate::send_test_email(&app, &to)
                .await
                .map_err(|e| e.to_string())?;
            println!(
                "queued test email {id}; a running worker delivers it (wrapt-server serve \
                 --with-worker), then open Mailpit at http://localhost:8025"
            );
            Ok(())
        }
        ServerCommand::Migrate { generation } => {
            let report = migrate::run(&app, generation)
                .await
                .map_err(|e| e.to_string())?;
            for migrator in &report.migration.migrators {
                println!(
                    "migrated {} ({}): applied {:?}",
                    migrator.schema, migrator.crate_name, migrator.applied
                );
            }
            for line in report.clickhouse_lines() {
                println!("{line}");
            }
            println!(
                "jobs synced at generation {}: queues changed {:?}, schedules created {:?}, \
                 updated {:?}, disabled {:?}",
                report.generation,
                report.sync.queues_changed,
                report.sync.schedules_created,
                report.sync.schedules_updated,
                report.sync.schedules_disabled
            );
            Ok(())
        }
        ServerCommand::Serve { .. } => Ok(()),
        ServerCommand::AnnounceRelease => {
            let changed = crate::settings::announce_release(&app)
                .await
                .map_err(|e| e.to_string())?;
            println!(
                "release announcement {}",
                if changed { "changed" } else { "unchanged" }
            );
            Ok(())
        }
    }
}

/// Runs a `privacy` command and returns its report. The startup checks run first (the database
/// matches the binary), so a restore never runs against a schema it does not know; the command
/// does not migrate.
///
/// # Errors
/// A failed startup check or a service failure, as a one-line message without personal data.
pub async fn run_privacy(
    app: &App,
    command: PrivacyCommand,
) -> Result<wrapt_privacy_api::RestoreReport, String> {
    match command {
        PrivacyCommand::RestoreTombstones => {
            app.startup_checks(None).await.map_err(|e| e.to_string())?;
            app.platform
                .privacy
                .restore_tombstones()
                .await
                .map_err(|e| e.to_string())
        }
    }
}

/// Runs a `service-accounts` command as the platform and returns the lines to print. `create`
/// prints the token once; nothing else ever shows one.
///
/// # Errors
/// A scope that does not parse, a refused input (a duplicate name, an expiry out of range), an
/// unknown id or a database failure, as a one-line message without a secret.
pub async fn run_service_accounts(
    app: &App,
    command: ServiceAccountsCommand,
) -> Result<Vec<String>, String> {
    let identity = &app.platform.identity;
    let cx = wrapt_core::Ctx::system("cli", app.platform.clock.clone());
    let accounts = identity.service_accounts();
    match command {
        ServiceAccountsCommand::Create {
            name,
            scope,
            expires_in_days,
        } => {
            let scopes = scope
                .iter()
                .map(|s| {
                    s.parse::<wrapt_core::principal::Scope>().map_err(|_| {
                        format!("`{s}` is not a scope (use module:level, such as sandbox:admin)")
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let created = accounts
                .create(
                    &cx,
                    wrapt_identity::CreateServiceAccount {
                        name,
                        scopes,
                        expires_in_days,
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(vec![
                format!("id: {}", created.id),
                format!("name: {}", created.name),
                format!("expires: {}", created.expires_at.as_jiff()),
                format!("token: {}", created.token),
                "The token is shown once and is not stored; keep it in the git-ignored .env \
                 (or the secret store) now."
                    .to_owned(),
            ])
        }
        ServiceAccountsCommand::List => {
            let list = accounts.list(&cx).await.map_err(|e| e.to_string())?;
            if list.is_empty() {
                return Ok(vec!["no service accounts".to_owned()]);
            }
            Ok(list
                .iter()
                .map(|a| {
                    let scopes: Vec<String> = a.scopes.iter().map(ToString::to_string).collect();
                    format!(
                        "{} {} scopes={} created={} token_expires={}",
                        a.id,
                        a.name,
                        scopes.join(","),
                        a.created_at.as_jiff(),
                        a.token_expires_at
                            .map_or_else(|| "-".to_owned(), |t| t.as_jiff().to_string()),
                    )
                })
                .collect())
        }
        ServiceAccountsCommand::Revoke { id } => {
            accounts.revoke(&cx, id).await.map_err(|e| e.to_string())?;
            Ok(vec![format!("revoked service account {id}")])
        }
    }
}

/// The message of a refused setup call: one line, never a secret.
fn setup_message(error: SetupError) -> String {
    match error {
        SetupError::Complete => "instance setup is complete; there is no setup link".to_owned(),
        SetupError::AdminExists => {
            "an admin already exists; use `admin reset-password --email <address>` to recover access"
                .to_owned()
        }
        SetupError::Invalid => "the setup request is not valid".to_owned(),
        SetupError::Policy(_) => "the password does not meet the policy".to_owned(),
        SetupError::Validation(code) => format!("invalid input ({code})"),
        SetupError::PasswordOff => {
            "password sign-in is off; repeat with --enable-password to turn it on for this step"
                .to_owned()
        }
        SetupError::NotFound => "no such person".to_owned(),
        SetupError::Error(IdentityError::AccountRequired) => {
            "Create the owner's account in Wrapt first (Settings).".to_owned()
        }
        SetupError::Error(e) => format!("setup failed: {e}"),
    }
}

/// `setup-token [--rotate]`: the lines to print. The token shows on two lines only: the link and
/// the setup code under it (OV1b D3).
///
/// # Errors
/// Setup is complete or an admin exists (one line each), or a database failure.
pub async fn run_setup_token(app: &App, rotate: bool) -> Result<Vec<String>, String> {
    let issued = app
        .platform
        .identity
        .instance()
        .issue_token(rotate)
        .await
        .map_err(setup_message)?;
    Ok(vec![
        format!("setup link: {}", issued.link),
        format!("setup code: {}", issued.code()),
        format!(
            "The link works once and expires {}; it is shown only now.",
            issued.expires_at.as_jiff()
        ),
    ])
}

/// `admin create|reset-password`: the lines to print. The link line is the only place a link
/// shows; nothing else carries a token or an address.
///
/// # Errors
/// A refused request as a one-line message without a secret.
pub async fn run_admin(app: &App, command: AdminCommand) -> Result<Vec<String>, String> {
    let instance = app.platform.identity.instance();
    match command {
        AdminCommand::Create {
            email,
            name,
            force_additional,
            complete_setup,
            enable_password,
        } => {
            let created = instance
                .admin_cli_create(NewCliAdmin {
                    email: &email,
                    display_name: name.as_deref(),
                    force_additional,
                    complete_setup,
                    enable_password,
                })
                .await
                .map_err(setup_message)?;
            let mut lines = vec![format!("created admin {}", created.user_id)];
            if created.password_enabled {
                lines.push("Password sign-in was off and is now on.".to_owned());
            }
            if created.setup_completed {
                lines.push("Instance setup is complete.".to_owned());
            }
            lines.push(format!("password link: {}", created.reset.link));
            lines.push(format!(
                "The link works once and expires {}; it is shown only now.",
                created.reset.expires_at.as_jiff()
            ));
            Ok(lines)
        }
        AdminCommand::ResetPassword {
            email,
            enable_password,
        } => {
            let issued = instance
                .admin_cli_reset_password(&email, enable_password)
                .await
                .map_err(setup_message)?;
            Ok(vec![
                format!("password link: {}", issued.link),
                format!(
                    "The link works once and expires {}; it is shown only now.",
                    issued.expires_at.as_jiff()
                ),
            ])
        }
    }
}

/// The start-up notice (OS6c, ADR-0120 section 2): when instance setup is pending, no admin
/// exists and no live link exists, a link is made and this is the one console line that carries
/// it. `None` for a completed instance, a pending one that has an admin, and when a live link
/// already exists. [`serve_with`] prints it on stderr, never through tracing.
///
/// # Errors
/// A database failure, as a message.
pub async fn setup_notice(app: &App) -> Result<Option<String>, String> {
    // A server a move created holds a preset setup code (OV4g): arm it first, so no random
    // start token is made while it is live.
    app.platform
        .identity
        .instance()
        .ensure_preset_token()
        .await
        .map_err(|e| format!("cannot prepare the preset setup code: {e}"))?;
    let issued = app
        .platform
        .identity
        .instance()
        .ensure_token_at_start()
        .await
        .map_err(|e| format!("cannot prepare the setup link: {e}"))?;
    Ok(issued.map(|issued| {
        format!(
            "Instance setup: open {} to create the first admin (works once, expires {}).\nsetup code: {}",
            issued.link,
            issued.expires_at.as_jiff(),
            issued.code()
        )
    }))
}

/// What [`serve_with`] is told besides the app and the token.
#[derive(Debug, Clone, Copy)]
pub struct ServeOptions {
    /// Also run the worker's tasks in this process.
    pub with_worker: bool,
    /// How long the realtime sockets get to leave on their own after `reconnect` before they are
    /// closed with `1012` (ADR-0005; [`wrapt_realtime::DEFAULT_DRAIN_GRACE`] by default).
    pub drain_grace: std::time::Duration,
}

impl ServeOptions {
    /// The defaults, with the worker's tasks as given.
    #[must_use]
    pub fn new(with_worker: bool) -> Self {
        Self {
            with_worker,
            drain_grace: wrapt_realtime::DEFAULT_DRAIN_GRACE,
        }
    }
}

/// Serves until `token` is cancelled: [`serve_with`] with the default options.
///
/// # Errors
/// As [`serve_with`].
pub async fn serve(app: &App, with_worker: bool, token: CancellationToken) -> Result<(), String> {
    serve_with(app, ServeOptions::new(with_worker), token).await
}

/// Serves until `token` is cancelled: the startup checks, then the HTTP server on `[server]
/// listen` (with the realtime socket) and, when `sandbox_listen` is set, the sandbox listener, when
/// `hooks_listen` is set, the webhook listener, and
/// with `with_worker` the worker's tasks, all under one supervisor, so a failure of any stops
/// the others.
///
/// The checks run before anything listens (plan D9); readiness answers 503 until they pass and
/// the realtime tailer has read the feed's head and the broadcaster listens.
///
/// **Shutdown.** When `token` is cancelled the realtime layer drains first (`reconnect` to every
/// socket, `1012` for those still open after `drain_grace`), and only then is the supervisor
/// told to stop, so the HTTP server is still up while the sockets leave.
///
/// # Errors
/// A failed startup check, a bind error, or the first failure of a supervised task, as a message.
pub async fn serve_with(
    app: &App,
    options: ServeOptions,
    token: CancellationToken,
) -> Result<(), String> {
    wrapt_http::install_panic_hook();
    let ServeOptions {
        with_worker,
        drain_grace,
    } = options;
    // The web app is checked first: a missing file refuses the start before anything else runs.
    let site = http::static_site(app)?;
    if app.platform.server.auto_migrate {
        let report = migrate::run_at_start(app)
            .await
            .map_err(|e| format!("auto-migrate failed: {e}"))?;
        tracing::info!(
            generation = report.generation,
            migration = ?report.migration,
            "auto-migrate finished"
        );
    }
    let started_at = app.platform.clock.now();
    let realtime = crate::realtime::ServerRealtime::new(app).map_err(|e| e.to_string())?;
    let handle = realtime.handle().clone();
    let release = app.platform.release.clone();
    app.platform
        .settings
        .on_change(std::sync::Arc::new(move |settings, changed| {
            if changed.iter().any(|key| {
                key == crate::settings::MAINTENANCE.name() || key == crate::settings::RELEASE.name()
            }) {
                crate::realtime::apply_system_state(&handle, settings, &release, started_at);
            }
        }));
    let readiness = http::Readiness::new();
    let mut extension_routers = Vec::new();
    let mut extension_tasks = Vec::new();
    for extension in app.server_extensions() {
        extension_routers.push(extension.router);
        extension_tasks.extend(extension.tasks);
    }
    let http_app = http::app_with_extensions(
        app,
        http::HttpOptions {
            readiness: readiness.clone(),
            realtime: Some(realtime.handle().clone()),
            site,
        },
        extension_routers,
    )
    .map_err(|e| e.to_string())?;

    let sandbox_app = match app.platform.server.sandbox_listen {
        Some(_) => Some(http::sandbox_app(app).map_err(|e| e.to_string())?),
        None => None,
    };

    let hooks_app = match app.platform.server.hooks_listen {
        Some(_) => Some(http::hooks_app(app).map_err(|e| e.to_string())?),
        None => None,
    };

    app.startup_checks(None).await.map_err(|e| e.to_string())?;
    // The instance mode before anything serves, so a restart during a move starts frozen; then
    // the watcher keeps it fresh and tells the sockets (OV4f, plan D2).
    app.platform.mode.set_kind(if with_worker {
        wrapt_relocation::mode::ProcessKind::ServerWithWorker
    } else {
        wrapt_relocation::mode::ProcessKind::Server
    });
    app.platform
        .mode
        .refresh()
        .await
        .map_err(|e| format!("the move mode could not be read: {e}"))?;
    // A move step that was running when the previous process stopped is over: the administrator
    // sees `failed{<step>, interrupted}` with Retry and Cancel (plan failure matrix).
    match app.platform.recover_move_attempts().await {
        Ok(0) => {}
        Ok(found) => tracing::warn!(found, "move: a step was interrupted by the restart"),
        Err(error) => tracing::warn!(?error, "move: interrupted steps could not be checked"),
    }
    // A claim of a computer's dial that the previous process was in the middle of is settled.
    match app.platform.recover_reverse_waits().await {
        Ok(0) => {}
        Ok(found) => tracing::warn!(found, "move: a claim was interrupted by the restart"),
        Err(error) => tracing::warn!(?error, "move: interrupted claims could not be checked"),
    }
    app.platform
        .settings
        .load()
        .await
        .map_err(|e| e.to_string())?;
    app.platform.load_plugin_states().await;
    // A saved mail configuration is live from the first request, also after a restart.
    crate::mail_settings::refresh_now(&app.platform).await;
    // The content sinks first: the company defaults name the steps the plugins register.
    app.platform.sync_content().await;
    app.platform.backfill_onboarding_policy().await?;
    // Single-user mode: the one person holds every data class (plan 2026-12-17-admin-menu-groups
    // D5). Covers instances from before the rule and plugin classes registered since. Best effort:
    // a failure is logged and the server starts anyway.
    if let Err(e) = app
        .platform
        .identity
        .instance()
        .ensure_single_user_grants()
        .await
    {
        tracing::warn!(error = %e, "cannot write the single-user grants");
    }
    crate::realtime::apply_system_state(
        realtime.handle(),
        &app.platform.settings,
        &app.platform.release,
        started_at,
    );
    // The collector of this installation's sites (ADR-0133), before the listener opens.
    #[cfg(feature = "bundled-plugins")]
    let collector = Box::pin(crate::collector::start(&app.platform)).await?;
    readiness.set_ready();
    // Operator output, not a log record: the link must never reach a tracing sink.
    if let Some(notice) = setup_notice(app).await? {
        eprintln!("{notice}");
    }

    let listen = app.platform.server.listen;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("cannot listen on {listen}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    tracing::info!(address = %bound, with_worker, "serving");

    #[cfg(feature = "bundled-plugins")]
    let public = crate::collector::front(collector.as_ref(), http_app);
    #[cfg(not(feature = "bundled-plugins"))]
    let public = axum::Router::new().fallback_service(http_app);
    let listener_done = CancellationToken::new();
    let done = listener_done.clone().drop_guard();
    let mut tasks = vec![Task::new(
        "http",
        move |token: CancellationToken| async move {
            let _done = done;
            http::serve_router(listener, public, token).await
        },
    )];
    #[cfg(feature = "bundled-plugins")]
    if let Some(collector) = &collector {
        tasks.push(collector.task(listener_done));
    }
    tasks.push(crate::settings::refresher_task(
        app.platform.settings.clone(),
    ));
    tasks.push(crate::plugin_gate::refresher_task(
        app.platform.plugin_gate.clone(),
        app.platform.plugins.clone(),
    ));
    // The programs of process plugins run beside the process that serves: it forwards to them.
    if let Some(programs) = app.platform.plugins.process_plugins().cloned() {
        tasks.push(crate::services::plugin_programs::recheck_task(
            programs.clone(),
            &app.platform.user_recheck,
        ));
        tasks.push(Task::new(
            "plugin-programs",
            move |token: CancellationToken| async move {
                programs.run(token).await;
                Ok::<(), String>(())
            },
        ));
    }
    #[cfg(feature = "bundled-plugins")]
    tasks.push(crate::modules::directory::openers::task(&app.platform));
    tasks.push(crate::relocation::mode_task(app.platform.mode.clone()));
    tasks.push(crate::relocation::left_homes::task(&app.platform));
    tasks.push(crate::relocation::banner_task(
        app.platform.mode.clone(),
        realtime.handle().clone(),
    ));
    // The supervisor's drain at shutdown needs the sandbox listener (a reused loopback one is the
    // controller's way to the core): it keeps serving until the supervisor is done.
    // Three supervisors share it (the managed local runner, the Lima runner and the terminal's
    // gateway): it is done when all are.
    let supervisor_done = CancellationToken::new();
    let local_done = CancellationToken::new();
    let lima_done = CancellationToken::new();
    // The terminal's gateway says through it which terminals ended.
    let terminal_done = CancellationToken::new();
    {
        let (local, lima, terminal, all) = (
            local_done.clone(),
            lima_done.clone(),
            terminal_done.clone(),
            supervisor_done.clone(),
        );
        tokio::spawn(async move {
            local.cancelled().await;
            lima.cancelled().await;
            terminal.cancelled().await;
            all.cancel();
        });
    }
    // The runner link hub (OV4c), once the sandbox listener is bound; stopped after the drain.
    let mut link_hub = None;
    if let (Some(sandbox_app), Some(sandbox_listen)) =
        (sandbox_app, app.platform.server.sandbox_listen)
    {
        let sandbox = tokio::net::TcpListener::bind(sandbox_listen)
            .await
            .map_err(|e| format!("cannot listen on {sandbox_listen}: {e}"))?;
        let bound = sandbox.local_addr().map_err(|e| e.to_string())?;
        tracing::info!(address = %bound, "serving the sandbox listener");
        link_hub = crate::modules::threads::start_link_hub(
            app,
            bound,
            wrapt_threads::runner::link::LinkOptions::default(),
        )
        .await;
        if link_hub.is_some() {
            // The driver of paired server rows works where the hub holds the agent channels.
            tasks.push(crate::relocation::paired::driver_task(&app.platform));
        }
        let done = supervisor_done.clone();
        tasks.push(Task::new(
            "http-sandbox",
            move |token: CancellationToken| {
                http::serve(
                    sandbox,
                    sandbox_app,
                    crate::local_runner::after_drain(token, done),
                )
            },
        ));
    }
    if let (Some(hooks_app), Some(hooks_listen)) = (hooks_app, app.platform.server.hooks_listen) {
        let hooks = tokio::net::TcpListener::bind(hooks_listen)
            .await
            .map_err(|e| format!("cannot listen on {hooks_listen}: {e}"))?;
        let bound = hooks.local_addr().map_err(|e| e.to_string())?;
        tracing::info!(address = %bound, "serving the hooks listener");
        tasks.push(Task::new("http-hooks", move |token: CancellationToken| {
            http::serve_hooks(hooks, hooks_app, token)
        }));
    }
    if let Some(blob) = &app.platform.files.local_blob {
        let router = wrapt_files::blob_router(
            blob.store.clone(),
            app.platform.clock.clone(),
            Some(app.platform.files_deps()),
        );
        let listener = tokio::net::TcpListener::bind(blob.listen)
            .await
            .map_err(|e| format!("cannot listen on {}: {e}", blob.listen))?;
        let bound = listener.local_addr().map_err(|e| e.to_string())?;
        tracing::info!(address = %bound, "serving the blob listener");
        tasks.push(Task::new("http-blob", move |token: CancellationToken| {
            http::serve_hooks(listener, router, token)
        }));
    }
    // Last, right before supervising: the worker's tasks start background work when built.
    if with_worker {
        let options = WorkerOptions {
            queues: app.worker.queues.clone(),
            broadcaster: Some(realtime.broadcaster()),
            ..WorkerOptions::default()
        };
        tasks.extend(worker::tasks(app, &options).map_err(|e| e.to_string())?);
    }
    tasks.extend(extension_tasks);
    // The managed local runner (OV2): the supervisor competes for its advisory lock in every
    // serving process, and while the guarded setting is off it only reads that setting.
    let (bind_requests, bind_inbox) = tokio::sync::mpsc::channel(4);
    let managed_listener = std::sync::Arc::new(crate::local_runner::ManagedListener::new(
        app.platform.server.sandbox_listen,
    ));
    managed_listener.bind_service(bind_requests);
    let supervisor = crate::local_runner::build_supervisor(app, managed_listener.clone());
    if app.platform.threads.local_runner.bind(supervisor.clone()) {
        let done = local_done.clone();
        tasks.push(Task::new(
            "local-runner",
            move |token: CancellationToken| async move {
                supervisor.run(token).await;
                done.cancel();
                Ok::<(), String>(())
            },
        ));
    } else {
        local_done.cancel();
    }
    // The terminal (ADR-0053): its gateway is a child of the server's and uses the same listener.
    if let Some(terminal) = app.platform.terminal.clone() {
        let platform = std::sync::Arc::new((*app.platform).clone());
        let listener = managed_listener.clone();
        let done = terminal_done.clone();
        tasks.push(Task::new(
            "terminal",
            move |token: CancellationToken| async move {
                crate::terminal::gateway::run(terminal, platform, listener, token).await;
                done.cancel();
                Ok::<(), String>(())
            },
        ));
    } else {
        terminal_done.cancel();
    }
    // The Lima runner (OV4i): its own supervisor and lock, the same listener. While its phase is
    // `off` it only reads the setting.
    let setup = crate::lima_setup::build_lima_setup(app, managed_listener.clone());
    let lima_supervisor =
        crate::lima_runner::build_lima_supervisor(app, managed_listener, Some(setup));
    if app
        .platform
        .threads
        .lima_runner
        .bind(lima_supervisor.clone())
    {
        let done = lima_done.clone();
        tasks.push(Task::new(
            "lima-runner",
            move |token: CancellationToken| async move {
                lima_supervisor.run(token).await;
                done.cancel();
                Ok::<(), String>(())
            },
        ));
    } else {
        lima_done.cancel();
    }
    let handle = realtime.handle().clone();
    tasks.extend(realtime.into_tasks());

    // The signal starts the drain; the supervisor stops after it.
    let inner = CancellationToken::new();
    let drainer = {
        let (outer, inner) = (token, inner.clone());
        tokio::spawn(async move {
            outer.cancelled().await;
            handle.drain(drain_grace).await;
            inner.cancel();
        })
    };
    // The managed listener outlives the supervisor's tasks: the controller drains its sandboxes
    // through it while the supervisor stops.
    let managed_token = CancellationToken::new();
    let listener_service =
        crate::local_runner::listener_service(app, bind_inbox, managed_token.clone());
    let result = tokio::select! {
        result = supervise(inner, worker::DEFAULT_DRAIN_TIMEOUT, tasks) => result,
        () = listener_service => unreachable!("the listener service never ends"),
    };
    managed_token.cancel();
    drainer.abort();
    if let Some(hub) = link_hub {
        hub.stop().await;
    }
    // The listeners have drained: write the MCP audit records still queued.
    app.flush_audit().await;
    result.map_err(|e| e.to_string())
}

/// What a command is, for the instance mode's gate (plan D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// `serve`: the mode picks the server.
    Serve,
    /// `move …`: runs in every mode and builds no app.
    Move,
    /// Any other command, by name: refused in `moved` and `receiving`.
    Other(&'static str),
}

/// What the instance mode makes of a command (plan D8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// Build the normal app.
    App,
    /// Serve the fenced target.
    Fenced,
    /// Serve the moved source.
    Moved,
    /// Only the configuration (`move …`).
    Bare,
    /// Refuse with this message (exit code 2).
    Refuse(String),
}

/// The dispatch table of plan D8: `serve` picks the server by mode; `move …` runs everywhere
/// without an app; every other command is refused in `moved` and `receiving`.
#[must_use]
pub fn dispatch(mode: wrapt_relocation_api::Mode, intent: Intent) -> Dispatch {
    use wrapt_relocation_api::Mode;
    match (mode, intent) {
        (_, Intent::Move) => Dispatch::Bare,
        (Mode::Receiving, Intent::Serve) => Dispatch::Fenced,
        (Mode::Moved, Intent::Serve) => Dispatch::Moved,
        (Mode::Receiving | Mode::Moved, Intent::Other(name)) => {
            Dispatch::Refuse(crate::relocation::startup::refusal(mode, name))
        }
        _ => Dispatch::App,
    }
}

/// What [`start`] made.
enum Boot {
    /// The normal app.
    App(Box<App>),
    /// The fenced target (`receiving`).
    Fenced(Box<AppConfig>),
    /// The moved source (`moved`), with where it moved.
    Moved(Box<AppConfig>, Option<String>),
    /// Only the configuration (`move …` commands).
    Bare(Box<AppConfig>),
}

fn command_name(command: &ServerCommand) -> &'static str {
    match command {
        ServerCommand::Serve { .. } => "wrapt-server serve",
        ServerCommand::Migrate { .. } => "wrapt-server migrate",
        ServerCommand::Seed(_) => "wrapt-server seed",
        ServerCommand::Fixtures { .. } => "wrapt-server fixtures",
        ServerCommand::Openapi => "wrapt-server openapi",
        ServerCommand::OfficialMarketplace => "wrapt-server official-marketplace",
        ServerCommand::Events => "wrapt-server events",
        ServerCommand::AnnounceRelease => "wrapt-server announce-release",
        ServerCommand::ServiceAccounts { .. } => "wrapt-server service-accounts",
        ServerCommand::SetupToken { .. } => "wrapt-server setup-token",
        ServerCommand::Admin { .. } => "wrapt-server admin",
        ServerCommand::Console { .. } => "wrapt-server console",
        ServerCommand::Privacy { .. } => "wrapt-server privacy",
        ServerCommand::SendTestEmail { .. } => "wrapt-server send-test-email",
        ServerCommand::Move { .. } => "wrapt-server move",
    }
}

/// Loads the configuration, starts telemetry, reads the instance mode (plan D8: the `relocation`
/// schema is migrated alone, the key overlay applied) and builds what the mode asks for.
async fn start(
    role: ProcessRole,
    intent: Intent,
    hooks: Option<std::sync::Arc<crate::relocation::MoveHooks>>,
) -> Result<Boot, CliError> {
    let map = env::environment().map_err(|e| e.to_string())?;
    let mut config = AppConfig::load(&Loader::new().environment(map)).map_err(|e| e.to_string())?;
    wrapt_telemetry::init(&config.telemetry).map_err(|e| e.to_string())?;
    tracing::info!(
        config = %wrapt_config::effective_config(&config),
        ?role,
        "effective configuration"
    );
    let state = crate::relocation::startup::prepare(&mut config).await?;
    crate::local_key::apply(&mut config)?;
    match dispatch(state.mode, intent) {
        Dispatch::Fenced => Ok(Boot::Fenced(Box::new(config))),
        Dispatch::Moved => Ok(Boot::Moved(Box::new(config), state.moved_to)),
        Dispatch::Refuse(message) => Err(CliError::refused(message)),
        Dispatch::Bare => Ok(Boot::Bare(Box::new(config))),
        Dispatch::App => {
            let overrides = Overrides {
                move_hooks: hooks,
                ..Overrides::default()
            };
            Ok(Boot::App(Box::new(
                build_with(config, role, overrides)
                    .await
                    .map_err(|e| e.to_string())?,
            )))
        }
    }
}

/// [`start`] for a command that needs the app: refused (exit code 2) in `moved` and `receiving`.
async fn start_app(role: ProcessRole, name: &'static str) -> Result<App, CliError> {
    match start(role, Intent::Other(name), None).await? {
        Boot::App(app) => Ok(*app),
        _ => Err(CliError::from(
            "the server did not start in its normal mode".to_owned(),
        )),
    }
}

/// `serve`: the normal server, the fenced target or the moved source, by the instance mode. A
/// restart asked for by the move (a claim, a commit, a release) drains the server and replaces
/// the process, so the next mode starts clean.
async fn run_serve(with_worker: bool) -> Result<(), CliError> {
    let token = shutdown_token();
    let restart = crate::relocation::serve::RestartSignal::new(token.clone());
    let hooks = std::sync::Arc::new(crate::relocation::server_hooks(&restart));
    let result = match start(ProcessRole::Server, Intent::Serve, Some(hooks.clone())).await? {
        Boot::App(app) => serve(&app, with_worker, token.clone()).await,
        Boot::Fenced(mut config) => {
            let (runtime, services) =
                crate::relocation::host_cli::host_services(&mut config, &hooks).await?;
            crate::relocation::serve::serve_fenced(
                &config,
                runtime,
                services,
                restart.clone(),
                token.clone(),
            )
            .await
        }
        Boot::Moved(mut config, moved_to) => {
            let runtime = crate::relocation::serve::MiniRuntime::open(&mut config).await?;
            let tasks =
                crate::relocation::moved::AppMovedTasks::from_config(&mut config, &runtime).await?;
            crate::relocation::serve::serve_moved(
                &config,
                runtime,
                moved_to,
                &tasks,
                restart.clone(),
                token.clone(),
            )
            .await
        }
        Boot::Bare(_) => Ok(()),
    };
    result?;
    if restart.requested().is_some() {
        return Err(CliError::from(crate::relocation::serve::exec_self()));
    }
    Ok(())
}

/// `move …`: the host's commands, in every instance mode.
async fn run_move(command: MoveCommand) -> Result<(), CliError> {
    if command == MoveCommand::Fingerprint {
        // The configuration only: no database, no mode, nothing written.
        let map = env::environment().map_err(|e| e.to_string())?;
        let config = AppConfig::load(&Loader::new().environment(map)).map_err(|e| e.to_string())?;
        println!(
            "{}",
            crate::relocation::host_cli::fingerprint_line(&config)?
        );
        return Ok(());
    }
    let Boot::Bare(mut config) = start(ProcessRole::Server, Intent::Move, None).await? else {
        return Err(CliError::from("the move commands need no app".to_owned()));
    };
    let hooks = crate::relocation::host_hooks();
    let lines = match command {
        MoveCommand::Discard => {
            let (_runtime, services) =
                crate::relocation::host_cli::host_services(&mut config, &hooks).await?;
            crate::relocation::host_cli::run_discard(&services).await?
        }
        MoveCommand::Accept { source_gone } => {
            let (_runtime, services) =
                crate::relocation::host_cli::host_services(&mut config, &hooks).await?;
            crate::relocation::host_cli::run_accept(
                &services,
                &crate::relocation::host_cli::HttpSourceProbe,
                source_gone,
            )
            .await?
        }
        MoveCommand::DeleteFallback {
            without_confirmation,
        } => {
            let runtime = crate::relocation::serve::MiniRuntime::open(&mut config).await?;
            let tasks =
                crate::relocation::moved::AppMovedTasks::from_config(&mut config, &runtime).await?;
            crate::relocation::host_cli::run_delete_fallback(
                &tasks,
                runtime.db.clone(),
                runtime.clock.clone(),
                without_confirmation,
            )
            .await?
        }
        MoveCommand::Reopen {
            target_never_served,
        } => {
            let app = build_with(*config, ProcessRole::Server, Overrides::default())
                .await
                .map_err(|e| e.to_string())?;
            crate::relocation::host_cli::run_reopen(
                &app,
                &wrapt_relocation::client::HttpTransports::default(),
                target_never_served,
            )
            .await?
        }
        MoveCommand::Fingerprint => unreachable!("answered before the start"),
        // Runs against the restored database with the imported keys (the overlay `start`
        // applied to the configuration): the same function the tests call in process.
        MoveCommand::RestoreFinish { receive } => {
            let app = build_with(*config, ProcessRole::Server, Overrides::default())
                .await
                .map_err(|e| e.to_string())?;
            let result = crate::relocation::restore::restore_finish(&app, receive).await;
            let line = match &result {
                Ok(report) => serde_json::to_string(report),
                Err(failure) => serde_json::to_string(failure),
            }
            .map_err(|e| e.to_string())?;
            println!("{}{line}", crate::relocation::restore::REPORT_PREFIX);
            return match result {
                Ok(_) => Ok(()),
                Err(failure) => Err(CliError::from(format!(
                    "the restore could not be finished: {}",
                    failure.reason
                ))),
            };
        }
    };
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// A token cancelled by SIGINT or SIGTERM.
#[must_use]
pub fn shutdown_token() -> CancellationToken {
    let token = CancellationToken::new();
    let cancel = token.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("shutting down");
        cancel.cancel();
    });
    token
}

#[cfg(unix)]
async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        tracing::error!("cannot install signal handlers");
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[cfg(not(unix))]
async fn wait_for_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
