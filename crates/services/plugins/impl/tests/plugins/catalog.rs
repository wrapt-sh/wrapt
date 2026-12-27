//! The catalog built from the first-party manifests: the same plugins as `plugins.lock`, the
//! core ones flagged, and the removable plugins (Meetings in PL5; Boards, Notes, Revenue, Tasks, Analytics, Web Analytics, Product Analytics and CRM and A/B Tests in PL7). No database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_plugin_sdk::manifest::{self, Options};
use wrapt_plugins::PluginCatalog;
use wrapt_testkit::workspace_root;

#[test]
fn the_first_party_catalog_matches_the_lock_and_the_flags() {
    let root = workspace_root();
    let lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("plugins.lock")).unwrap()).unwrap();
    let mut manifests = Vec::new();
    for p in lock["plugins"].as_array().unwrap() {
        let path = root
            .join(p["path"].as_str().unwrap())
            .join(manifest::FILE_NAME);
        manifests.push(manifest::read_with(&path, &Options { first_party: true }).unwrap());
    }
    let catalog = PluginCatalog::from_manifests(&manifests);
    let core: Vec<&str> = ["loops", "shell", "threads"].to_vec();
    const REMOVABLE: &[&str] = &[
        "meetings",
        "boards",
        "notes",
        "revenue",
        "tasks",
        "analytics",
        "web-analytics",
        "product-analytics",
        "mail",
        "campaigns",
        "crm",
        "directory",
        "ab-tests",
        "meta-ads-connector",
        "google-ads-connector",
        "linkedin-ads-connector",
    ];
    for m in &manifests {
        let e = catalog.entry(&m.plugin.id);
        assert_eq!(e.core, core.contains(&m.plugin.id.as_str()), "{}", e.id);
        assert_eq!(
            e.removable,
            REMOVABLE.contains(&m.plugin.id.as_str()),
            "{}",
            e.id
        );
    }
    assert_eq!(
        catalog
            .requires_closure("threads")
            .into_iter()
            .collect::<Vec<_>>(),
        ["loops"]
    );
    assert_eq!(
        // Mail and Campaigns declare CRM `optional` since PL7, so nothing requires it.
        catalog.dependents("crm").into_iter().collect::<Vec<_>>(),
        Vec::<&str>::new()
    );
    // An unknown plugin is non-removable, non-core, requires nothing.
    let unknown = catalog.entry("not-in-catalog");
    assert!(!unknown.removable && !unknown.core && unknown.requires.is_empty());
}

/// An installed record written before the Wrapt sweep keeps `compat.workplace` in the stored
/// manifest (`plugins.plugin_version.manifest`); it still reads (ADR-0124, WR3 removes the alias),
/// and what is stored again keeps the old key, so a rollback still reads it.
#[test]
fn a_stored_manifest_written_before_the_sweep_still_reads_and_is_written_with_the_old_key() {
    let stored = serde_json::json!({
        "plugin": {
            "id": "acme-helpdesk", "name": "Helpdesk", "version": "1.2.0", "kind": "module",
            "tier": "native", "license": "Apache-2.0",
            "repository": "https://git.example/workplace-plugins/acme-helpdesk",
            "authors": ["Example Maintainers"], "description": "A fictional helpdesk."
        },
        "compat": { "workplace": ">=1.0, <2", "plugin_api": "1" }
    });
    let catalog = PluginCatalog::from_manifests(&[])
        .with_installed(&[("acme-helpdesk".to_owned(), stored.clone())]);
    assert!(
        catalog.ids().contains(&"acme-helpdesk".to_owned()),
        "the pre-sweep record is part of the catalog"
    );
    let parsed: wrapt_plugin_sdk::manifest::Manifest = serde_json::from_value(stored).unwrap();
    let again = serde_json::to_value(&parsed).unwrap();
    assert_eq!(again["compat"]["workplace"], ">=1.0, <2");
    assert!(again["compat"].get("wrapt").is_none());
}

#[test]
fn the_catalog_answers_closures_optional_dependents_and_requires_order_for_a_foundation() {
    use std::collections::BTreeSet;
    let entry = |id: &str, requires: &[&str], optional: &[&str], foundation: bool| {
        let mut e = wrapt_plugins::CatalogEntry::from_manifest(
            &wrapt_plugin_sdk::manifest::read_with(
                wrapt_testkit::workspace_root().join("crates/modules/shell/wrapt-plugin.json"),
                &Options { first_party: true },
            )
            .unwrap(),
        );
        e.id = id.to_owned();
        e.core = false;
        e.requires = requires.iter().map(|s| (*s).to_owned()).collect();
        e.optional = optional.iter().map(|s| (*s).to_owned()).collect();
        e.foundation = foundation;
        e
    };
    let catalog = PluginCatalog::new([
        entry("fnd", &[], &[], true),
        entry("a", &["fnd"], &[], false),
        entry("b", &["a"], &[], false),
        entry("c", &[], &["fnd"], false),
    ]);
    assert!(catalog.is_foundation("fnd") && !catalog.is_foundation("a"));
    assert!(!catalog.is_foundation("unknown"));
    assert_eq!(
        catalog
            .dependents_closure("fnd")
            .into_iter()
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(
        catalog
            .optional_dependents("fnd")
            .into_iter()
            .collect::<Vec<_>>(),
        ["c"]
    );
    let ids: BTreeSet<String> = ["b", "fnd", "a"].iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(catalog.in_requires_order(&ids), ["fnd", "a", "b"]);
}
