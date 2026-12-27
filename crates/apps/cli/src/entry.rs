//! The process entry point shared by the `wrapt` binary and the deprecated `harness` alias.

use std::process::ExitCode;

use crate::store::{HARNESS_SERVICE, LEGACY_SERVICE};
use crate::{Env, Io, KeyringStore, MigratingStore, TokenStore, UnavailableStore};

/// The entry point of a deprecated alias binary: one notice on stderr naming `wrapt` and WR3,
/// then exactly `wrapt` (ADR-0124).
#[must_use]
#[allow(clippy::print_stderr)]
pub fn main_alias(name: &str) -> ExitCode {
    eprintln!("warning: `{name}` is now `wrapt`; this alias is removed in WR3");
    main_process()
}

/// The process entry point shared by `wrapt` and its deprecated aliases.
#[must_use]
pub fn main_process() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln_error(&format!("cannot start the runtime: {e}"));
            return ExitCode::from(1);
        }
    };
    // Without a keychain (other targets) WRAPT_TOKEN still works; `auth login` explains.
    // The keychain services are read `wrapt`, then `workplace`, then `harness`: an entry found
    // under an older one is copied to the new one and the old entry removed after the copy
    // (ADR-0124, removed in WR3).
    let store: Box<dyn TokenStore> = match KeyringStore::new() {
        Ok(primary) => match (
            KeyringStore::with_service(LEGACY_SERVICE),
            KeyringStore::with_service(HARNESS_SERVICE),
        ) {
            (Ok(workplace), Ok(harness)) => Box::new(MigratingStore::new(
                primary,
                MigratingStore::new(workplace, harness),
            )),
            (Ok(workplace), Err(_)) => Box::new(MigratingStore::new(primary, workplace)),
            (Err(_), _) => Box::new(primary),
        },
        Err(error) => Box::new(UnavailableStore(error)),
    };
    let code = runtime.block_on(crate::run(
        std::env::args_os(),
        Env::from_process(),
        Io::process(),
        store.as_ref(),
    ));
    // Tokio's stdin read cannot be cancelled. A ProxyCommand must exit when the gateway
    // closes even if OpenSSH still holds its stdin open; do not wait for that blocking read.
    runtime.shutdown_background();
    code
}

#[allow(clippy::print_stderr)]
fn eprintln_error(message: &str) {
    eprintln!(
        "{{\"code\":\"cli_error\",\"message\":{message:?},\"retryable\":false,\"hint\":null}}"
    );
}
