//! `wrapt-server`: a thin binary over `wrapt-app`'s command line.

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    wrapt_app::cli::server_main().await
}
