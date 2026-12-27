//! `apps/web/security-headers.json` (OS3b D6): the policy the server serves with the built app.
//! DB-free.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

fn web(file: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../apps/web")
            .join(file),
    )
    .unwrap()
}

fn hashes(sources: &Value) -> BTreeSet<String> {
    sources
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .filter(|s| s.starts_with("'sha"))
        .collect()
}

#[test]
fn the_headers_file_loads_through_the_server_loader_and_matches_csp_json() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<!doctype html>").unwrap();
    std::fs::write(
        dir.path().join("security-headers.json"),
        web("security-headers.json"),
    )
    .unwrap();
    wrapt_http::StaticSite::load(dir.path(), &BTreeMap::new()).unwrap();

    let file: Value = serde_json::from_str(&web("security-headers.json")).unwrap();
    let script = &file["content_security_policy"]["script-src"];
    assert!(
        script.as_array().unwrap().iter().any(|s| s == "'self'"),
        "{script}"
    );
    let csp: Value = serde_json::from_str(&web("csp.json")).unwrap();
    assert_eq!(hashes(script), hashes(&csp["script-src"]));
    assert!(!hashes(script).is_empty());
    assert_eq!(file["headers"]["X-Content-Type-Options"], "nosniff");
    assert_eq!(
        file["headers"]["Referrer-Policy"],
        "strict-origin-when-cross-origin"
    );
    // The policy ends every page's framing and plugins, as the chart's does today.
    let policy = &file["content_security_policy"];
    assert_eq!(policy["object-src"][0], "'none'");
    assert_eq!(policy["frame-ancestors"][0], "'none'");
}
