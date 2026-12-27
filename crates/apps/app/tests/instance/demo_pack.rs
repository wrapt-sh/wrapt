//! The demo pack has one source.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// One source: the built-in `demo` pack (what `wrapt seed apply demo` sends) is the same text the
/// Analytics development seed embeds.
#[test]
fn the_demo_pack_and_the_development_seed_share_one_source() {
    let files = wrapt_app::seedpack::builtin_files("demo").expect("the demo pack");
    let on_disk =
        std::fs::read_to_string(root().join("seed-packs/demo/analytics/metrics.yaml")).unwrap();
    assert_eq!(files["analytics/metrics.yaml"], on_disk);
    assert_eq!(wrapt_analytics::INITIAL_YAML, on_disk);
    for (name, text) in &files {
        let disk = std::fs::read_to_string(root().join("seed-packs/demo").join(name)).unwrap();
        assert_eq!(text, &disk, "{name}");
    }
}
