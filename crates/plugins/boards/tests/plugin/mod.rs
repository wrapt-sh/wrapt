//! What is special about the plugin of these tests.

use serde_json::{Value, json};

pub(crate) const ID: &str = "boards";
pub(crate) const PREFIXES: &[&str] = &["B"];
pub(crate) const VERSION: &str = "0.1.0";
/// The release of Wrapt that the server of a test is. The version in `Cargo.toml` is an older one.
pub(crate) const RELEASE: &str = "0.2.0";
/// Whether the plugin is one of Wrapt's own, whose id nobody else may use.
pub(crate) const FIRST_PARTY: bool = true;
pub(crate) const PACKAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/package");
pub(crate) const BASELINE: &str = "20270102090000_baseline.sql";
/// The name of the program in the package, and the program itself.
pub(crate) const PROGRAM: &str = "wrapt-plugin-boards";
pub(crate) const EXECUTABLE: &str = env!("CARGO_BIN_EXE_wrapt-plugin-boards");
/// Where the plugin takes the sockets of pages.
pub(crate) const LIVE: &str = "/boards/collab";
pub(crate) const SCRATCH: &str = env!("CARGO_TARGET_TMPDIR");

/// The screens, as `plugin-web.json` lists them.
pub(crate) fn screens() -> Value {
    json!([{
        "id": ID,
        "label": "Boards",
        "icon": "boards",
        "basePath": "/boards",
        "nav": {"placement": "top", "order": 55},
        "prefixes": PREFIXES,
    }])
}
