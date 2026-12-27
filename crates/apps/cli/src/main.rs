//! The `wrapt` binary: a thin shell over [`wrapt_cli::run`].

use std::process::ExitCode;

fn main() -> ExitCode {
    wrapt_cli::entry::main_process()
}
