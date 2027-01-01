//! `sqlx::migrate!` embeds `migrations/` at compile time but cannot track the directory on
//! stable Rust: without this, an incremental build keeps the old list when a migration is
//! added.
//!
//! The official marketplace of the build is `official-marketplace.json`. For a trial with other
//! keys `WRAPT_OFFICIAL_MARKETPLACE` names another file while building; a server that was built
//! cannot be given another one.

use std::path::PathBuf;

const FILE: &str = "official-marketplace.json";
const OTHER_FILE: &str = "WRAPT_OFFICIAL_MARKETPLACE";

#[allow(clippy::print_stdout)] // Cargo build-script directives must be written to stdout.
fn main() -> Result<(), String> {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-env-changed={OTHER_FILE}");
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").ok_or("no manifest folder")?);
    let file = std::env::var_os(OTHER_FILE).map_or_else(|| here.join(FILE), PathBuf::from);
    if !file.is_absolute() {
        return Err(format!("{OTHER_FILE} must be an absolute path"));
    }
    println!("cargo:rerun-if-changed={}", file.display());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("no output folder")?);
    std::fs::copy(&file, out.join(FILE))
        .map_err(|e| format!("the official marketplace {}: {e}", file.display()))?;
    Ok(())
}
