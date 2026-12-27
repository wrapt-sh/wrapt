//! `sqlx::migrate!` embeds `migrations/` at compile time but cannot track the directory on
//! stable Rust: without this, an incremental build keeps the old list when a migration is added.
//! The Ask prompts are hash-locked (`prompts.lock`, ADR-0013): a changed version fails the build.

#[allow(clippy::print_stdout)] // Cargo build-script directives must be written to stdout.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=prompts");
    println!("cargo:rerun-if-changed=prompts.lock");
    let root = std::env::var_os("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|| panic!("CARGO_MANIFEST_DIR is required"));
    if let Err(errors) = wrapt_ai_api::prompts::verify_lock(std::path::Path::new(&root)) {
        panic!("{}", errors.join("\n"));
    }
}
