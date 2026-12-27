//! `wrapt-testkit`: small database tools for local development and CI (plan D14, section 5.3).
//!
//! ```text
//! DATABASE_URL=postgres://… wrapt-testkit migrate [--create-database]
//! ```
//!
//! `migrate` runs every migrator of `crates/platform/db/migrators.toml` (from the workspace
//! checkout, through [`wrapt_testkit::workspace_plan`]) on the database `DATABASE_URL` names.
//! The target is read from the environment only, never from a flag, so a password never lands on
//! a command line. With `--create-database` the database is created first, through the server's
//! `postgres` maintenance database. `cargo xtask db migrate` forwards here.

// A command-line tool: stdout and stderr are its interface.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::process::ExitCode;
use std::str::FromStr;

use clap::{Parser, Subcommand};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection, query_scalar, raw_sql};
use tracing_subscriber::EnvFilter;
use wrapt_db::migrate::{MigrationReport, run_all};
use wrapt_testkit::{TestKitError, workspace_plan};

const URL_VAR: &str = "DATABASE_URL";

/// Database tools for Wrapt development and CI.
#[derive(Debug, Parser)]
#[command(name = "wrapt-testkit", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
enum Command {
    /// Run every migrator of the workspace on the database named by DATABASE_URL.
    Migrate {
        /// Create the database first when it does not exist (through the server's `postgres`
        /// maintenance database).
        #[arg(long)]
        create_database: bool,
    },
}

/// The log filter: `RUST_LOG` when set and valid, else `info`.
fn log_filter(rust_log: Option<&str>) -> EnvFilter {
    rust_log
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new("info"))
}

/// A subscriber that writes events (such as `run_all`'s progress and lock-wait warnings) to
/// `writer`. No event or field here carries the database URL.
fn subscriber<W>(filter: EnvFilter, writer: W) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_target(false)
        .finish()
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // Ignore an error: a subscriber may already be set (it only means events go there).
    let _ = tracing::subscriber::set_global_default(subscriber(
        log_filter(std::env::var("RUST_LOG").ok().as_deref()),
        std::io::stderr,
    ));
    let result = match cli.command {
        Command::Migrate { create_database } => migrate(create_database).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("wrapt-testkit: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The database URL from the environment, parsed. The value is never echoed.
fn target() -> Result<(PgConnectOptions, String), TestKitError> {
    let url = std::env::var(URL_VAR).map_err(|_| {
        TestKitError::Usage(format!(
            "{URL_VAR} is not set: export it, for example {URL_VAR}=postgres://user@127.0.0.1:5432/wrapt_dev (a URL is never taken from a flag)"
        ))
    })?;
    let options = PgConnectOptions::from_str(&url)
        .map_err(|_| TestKitError::InvalidSetting { name: URL_VAR })?;
    let database = options
        .get_database()
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| TestKitError::Usage(format!("{URL_VAR} must name a database")))?;
    Ok((options, database))
}

/// A double-quoted identifier.
fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

async fn create_database_if_missing(
    options: &PgConnectOptions,
    database: &str,
) -> Result<bool, TestKitError> {
    let mut maintenance = PgConnection::connect_with(&options.clone().database("postgres"))
        .await
        .map_err(TestKitError::database(
            "connecting to the maintenance database `postgres`",
        ))?;
    let outcome = async {
        let exists: bool =
            query_scalar("SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)")
                .bind(database)
                .fetch_one(&mut maintenance)
                .await
                .map_err(TestKitError::database("looking for the database"))?;
        if exists {
            return Ok(false);
        }
        raw_sql(AssertSqlSafe(format!(
            "CREATE DATABASE {}",
            quote(database)
        )))
        .execute(&mut maintenance)
        .await
        .map_err(TestKitError::database(format!(
            "creating database {database}"
        )))?;
        Ok(true)
    }
    .await;
    let _ = maintenance.close().await;
    outcome
}

async fn migrate(create_database: bool) -> Result<(), TestKitError> {
    let (options, database) = target()?;
    if create_database {
        if create_database_if_missing(&options, &database).await? {
            println!("created database {database}");
        } else {
            println!("database {database} already exists");
        }
    }
    let plan = workspace_plan().await?;
    // `run_all` needs a connection of its own (it releases every advisory lock on it).
    let mut conn = PgConnection::connect_with(&options)
        .await
        .map_err(TestKitError::database(format!(
            "connecting to database {database}"
        )))?;
    let report = run_all(&mut conn, &plan).await;
    let _ = conn.close().await;
    print_report(&database, &report?);
    Ok(())
}

fn print_report(database: &str, report: &MigrationReport) {
    println!("migrated database {database}:");
    if report.migrators.is_empty() {
        println!("  (no migrators are declared in migrators.toml)");
    }
    for m in &report.migrators {
        if m.applied.is_empty() {
            println!("  {} ({}): up to date", m.schema, m.crate_name);
        } else {
            let versions = m
                .applied
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "  {} ({}): applied {} migration(s): {versions}",
                m.schema,
                m.crate_name,
                m.applied.len()
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("wrapt-testkit").chain(args.iter().copied()))
    }

    #[test]
    fn migrate_parses_with_and_without_the_flag() {
        assert_eq!(
            parse(&["migrate"]).unwrap().command,
            Command::Migrate {
                create_database: false
            }
        );
        assert_eq!(
            parse(&["migrate", "--create-database"]).unwrap().command,
            Command::Migrate {
                create_database: true
            }
        );
    }

    #[test]
    fn there_is_no_url_flag_and_no_unknown_subcommand() {
        assert!(parse(&["migrate", "--database-url", "postgres://x"]).is_err());
        assert!(parse(&["migrate", "--url=postgres://x"]).is_err());
        assert!(parse(&["frobnicate"]).is_err());
        assert!(parse(&[]).is_err());
    }

    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;
        fn make_writer(&'a self) -> Capture {
            self.clone()
        }
    }

    fn logged(rust_log: Option<&str>) -> String {
        let capture = Capture::default();
        tracing::subscriber::with_default(
            subscriber(log_filter(rust_log), capture.clone()),
            || {
                tracing::info!(schema = "tasks", "migrator finished");
                tracing::warn!("migration advisory lock is held by another session; waiting");
                tracing::debug!("a debug detail");
            },
        );
        let bytes = capture.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn info_and_warn_events_reach_the_writer_by_default() {
        let text = logged(None);
        assert!(
            text.contains("migrator finished") && text.contains("schema=\"tasks\""),
            "{text}"
        );
        assert!(text.contains("WARN") && text.contains("waiting"), "{text}");
        assert!(!text.contains("debug detail"), "{text}");
    }

    #[test]
    fn rust_log_sets_the_level_and_a_bad_value_falls_back_to_info() {
        assert!(logged(Some("debug")).contains("debug detail"));
        assert!(!logged(Some("warn")).contains("migrator finished"));
        assert!(logged(Some("not=a=valid[filter")).contains("migrator finished"));
    }

    #[test]
    fn identifiers_are_quoted() {
        assert_eq!(quote("kr2_smoke"), "\"kr2_smoke\"");
        assert_eq!(quote("a\"b"), "\"a\"\"b\"");
    }
}
