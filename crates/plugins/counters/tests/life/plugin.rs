//! What is special about the plugin of these tests.

use serde_json::{Value, json};

pub(crate) const ID: &str = "counters";
pub(crate) const PREFIXES: &[&str] = &["CNT"];
pub(crate) const VERSION: &str = "1.0.0";
/// The release of Wrapt that the server of a test is.
pub(crate) const RELEASE: &str = "0.1.0";
/// Whether the plugin is one of Wrapt's own, whose id nobody else may use.
pub(crate) const FIRST_PARTY: bool = false;
pub(crate) const PACKAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/package");
pub(crate) const BASELINE: &str = "20261231120000_baseline.sql";
/// The name of the program in the package, and the program itself.
pub(crate) const PROGRAM: &str = "wrapt-plugin-counters";
pub(crate) const EXECUTABLE: &str = env!("CARGO_BIN_EXE_wrapt-plugin-counters");
/// Where the plugin takes the sockets of pages.
pub(crate) const LIVE: &str = "/counters/live";
pub(crate) const SCRATCH: &str = env!("CARGO_TARGET_TMPDIR");

/// The screens, as `plugin-web.json` lists them.
pub(crate) fn screens() -> Value {
    json!([{
        "id": ID,
        "label": "Counters",
        "icon": "hash",
        "basePath": "/tally",
        "nav": {"placement": "top", "order": 45},
        "prefixes": ["CNT"],
    }])
}
