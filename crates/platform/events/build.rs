//! `sqlx::migrate!` embeds `migrations/` and `migrations-audit/` at compile time but cannot track
//! the directories on stable Rust: without this, an incremental build keeps the old list when a
//! migration is added.

#[allow(clippy::print_stdout)] // Cargo build-script directives must be written to stdout.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=migrations-audit");
}
