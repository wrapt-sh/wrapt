//! What this build contains: every plugin of ours by default, the core alone without the
//! `bundled-plugins` feature. A test that compares a list with the composed app keeps one list,
//! and the names of the plugins that are not in the build are taken out of it here.

use std::path::PathBuf;

use wrapt_plugin_sdk::manifest::{self, Manifest, Options};

/// The manifests of our plugins on disk: the scan roots of `plugin-check`.
pub fn manifests() -> Vec<Manifest> {
    let mut out = Vec::new();
    for dir in ["../../modules", "../../services/integrations"] {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(dir);
        for entry in std::fs::read_dir(&root).unwrap() {
            let path = entry.unwrap().path().join(manifest::FILE_NAME);
            if path.is_file() {
                out.push(manifest::read_with(&path, &Options { first_party: true }).unwrap());
            }
        }
    }
    out.sort_by(|a, b| a.plugin.id.cmp(&b.plugin.id));
    assert!(out.len() >= 16, "found only {} manifests", out.len());
    assert!(out.iter().any(|m| m.plugin.id == "meta-ads-connector"));
    out
}

/// Whether this build contains the plugin of `manifest`.
pub fn contains(manifest: &Manifest) -> bool {
    cfg!(feature = "bundled-plugins") || manifest.plugin.core
}

/// The module and schema names of our plugins that this build does not contain.
pub fn absent_modules() -> Vec<String> {
    manifests()
        .iter()
        .filter(|m| !contains(m))
        .filter_map(|m| m.native.as_ref())
        .flat_map(|native| [native.legacy_module.clone(), native.schema.clone()])
        .flatten()
        .collect()
}

/// Whether `name` (`module`, `module.rest` or `module_rest`) is not of a plugin that this build lacks.
pub fn in_this_build(name: &str) -> bool {
    !of_this_build(&[name]).is_empty()
}

/// `names` (`module`, `module.rest` or `module_rest`) without those of the plugins that are not in this build.
pub fn of_this_build<'a>(names: &[&'a str]) -> Vec<&'a str> {
    let absent = absent_modules();
    names
        .iter()
        .filter(|name| {
            !absent.iter().any(|a| {
                name.strip_prefix(a.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '_', ':']))
            })
        })
        .copied()
        .collect()
}

/// The members of the JSON object `all` whose names are not of a plugin that this build lacks.
pub fn members_of_this_build(mut all: serde_json::Value) -> serde_json::Value {
    all.as_object_mut()
        .unwrap()
        .retain(|name, _| in_this_build(name));
    all
}
