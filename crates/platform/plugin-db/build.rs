//! `sqlx::migrate!` embeds `migrations/` at compile time but cannot track the directory on
//! stable Rust: without this, an incremental build keeps the old list when a migration is
//! added.

#[allow(clippy::print_stdout)] // Cargo build-script directives must be written to stdout.
fn main() {
    println!("cargo:rerun-if-changed=migrations-wrapt_api_v1");
    println!("cargo:rerun-if-changed=migrations");
}
