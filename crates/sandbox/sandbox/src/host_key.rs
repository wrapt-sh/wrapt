//! The managed local runner's key identity (OV3, plan D6, ADR-0125 section 9 M2).
//!
//! `control --host-key <path>` names an Ed25519 key in OpenSSH format. It is created `0600` the
//! first time (with the `<path>.pub` line beside it), reused afterwards, and its fingerprint is
//! the host provider's backend identity, `host-key:SHA256:<fingerprint>`, instead of
//! `host:<hostname>`: renaming the laptop no longer makes it another runner. The helpers are the
//! OV4b machine-key ones of `wrapt-runner-pairing`.

use std::path::Path;

use wrapt_runner_pairing::MachineKey;

/// The prefix of a key identity.
pub const KEY_PREFIX: &str = "host-key:";
/// The prefix of the hostname identity a file-configured host profile keeps.
pub const HOST_PREFIX: &str = "host:";

/// `host-key:SHA256:<fingerprint>` of the key at `path`, which is created (mode `0600`) when it
/// does not exist yet.
///
/// # Errors
/// The key file cannot be read or created, or is not an Ed25519 OpenSSH private key.
pub fn identity(path: &Path) -> Result<String, String> {
    let key = MachineKey::load_or_create(path).map_err(|e| {
        format!(
            "the host key {} could not be read or created: {e}",
            path.display()
        )
    })?;
    Ok(format!("{KEY_PREFIX}{}", key.fingerprint()))
}

/// The hostname identity, `host:<hostname>`: what a profile without `--host-key` announces.
#[must_use]
pub fn hostname_identity() -> String {
    let name = std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "local".into());
    format!("{HOST_PREFIX}{name}")
}
