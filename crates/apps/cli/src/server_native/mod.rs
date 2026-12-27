//! `wrapt server run --no-docker`: the server on this computer with no container (OV3,
//! ADR-0116 section 4).
//!
//! `wrapt-server serve --with-worker` runs natively beside one PostgreSQL 17 server process with
//! a private data directory, both on `127.0.0.1`, both in the foreground of this command. The
//! desktop app drives it with `--json` and owns the restart policy; this command has none.
//! Secrets come from the same `fill_secrets` table as the Compose mode and are never printed.
//!
//! The logic sits behind a small [`core::Host`] seam (clock, port prober, readiness probe, stop
//! flag) so the tests run it with fake `postgres`, `initdb`, `pg_ctl`, `pg_isready`, `pg_dump`,
//! `psql`, `npm` and `wrapt-server` scripts and no real waiting. Unix only: other platforms get
//! a one-line refusal so the CLI still compiles there.

use std::path::PathBuf;

use clap::Args;

use crate::{Env, Io};

#[cfg(unix)]
mod core;
#[cfg(all(unix, test))]
mod tests;

/// Options of `server run`.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// Run the server natively, with no Docker (the only mode so far).
    #[arg(long)]
    pub no_docker: bool,
    /// The directory that holds the data, the logs and the settings (default
    /// `~/.workplace/server-native`).
    #[arg(long, value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// The directory of `wrapt-server`, `config/`, `dist/` and `toolchain/` (default: the
    /// directory of this `wrapt`).
    #[arg(long, value_name = "DIR")]
    pub bin_dir: Option<PathBuf>,
    /// The directory of the PostgreSQL 17 programs, tried before the usual places.
    #[arg(long, value_name = "DIR")]
    pub pg_bin_dir: Option<PathBuf>,
    /// One JSON object per line on stdout instead of text.
    #[arg(long)]
    pub json: bool,
    /// Stop, in order, once the parent of this command is no longer PID: the program that started
    /// it exited. The desktop app passes its own pid, so a server it started never outlives it,
    /// even when the app ended before this command started.
    #[arg(long, value_name = "PID")]
    pub stop_with_parent: Option<u32>,
}

/// Runs `server run` and returns the process exit code.
#[cfg(unix)]
pub async fn run(args: &RunArgs, env: &Env, io: &mut Io) -> u8 {
    core::run(args, env, io).await
}

/// Runs `server run` and returns the process exit code.
#[cfg(not(unix))]
pub async fn run(_args: &RunArgs, _env: &Env, io: &mut Io) -> u8 {
    use std::io::Write as _;
    let _ = writeln!(
        io.err,
        "wrapt server: `server run --no-docker` is not available on this platform yet"
    );
    1
}
