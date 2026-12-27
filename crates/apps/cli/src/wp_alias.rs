//! The deprecated `wp` binary: the old name of `wrapt` (ADR-0124). It prints one notice on
//! stderr and then runs exactly as `wrapt`. Removed in WR3.

use std::process::ExitCode;

fn main() -> ExitCode {
    wrapt_cli::entry::main_alias("wp") // legacy (ADR-0124): removed in WR3
}
