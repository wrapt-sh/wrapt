//! Repository automation (`cargo xtask <command>`).
// This is a CLI (like `wrapt-cli`): printing is its interface.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    xtask::main_with(&xtask::Cli::parse())
}
