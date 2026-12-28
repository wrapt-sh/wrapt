//! `provides.directory`: the identifiers, fields and sections a plugin adds to people,
//! organizations and accounts (ADR-0126 section 7).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use wrapt_plugin_sdk::directory::{AttributeType, DirectoryEntity, DirectoryRule, ValueFormat};
use wrapt_plugin_sdk::manifest::{self, Manifest, ManifestError};

fn fixture(dir: &str, name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
        .join(format!("{name}.json"))
}

fn good(name: &str) -> Manifest {
    manifest::read(fixture("good", name)).unwrap()
}

/// The rule a bad fixture breaks, with the text the plugin author reads.
fn broken(name: &str) -> (DirectoryRule, String) {
    let error = manifest::read(fixture("bad", name)).expect_err(name);
    let text = error.to_string();
    match error {
        ManifestError::DirectoryInvalid { rule, .. } => (rule, text),
        other => panic!("{name}: {other}"),
    }
}

#[test]
fn a_plugin_declares_kinds_attributes_and_sections() {
    let m = good("directory-native");
    let d = &m.provides.directory;
    assert_eq!(d.identifier_kinds[0].kind, "acme-billing.customer");
    assert_eq!(d.identifier_kinds[0].entity, DirectoryEntity::Organization);
    assert_eq!(d.identifier_kinds[0].data_class.as_deref(), Some("revenue"));
    assert_eq!(d.attributes[0].field_type, AttributeType::Select);
    assert_eq!(d.attributes[0].options.choices, ["free", "team"]);
    assert_eq!(d.attributes[1].entity, DirectoryEntity::Account);
    assert_eq!(d.attributes[1].data_class, None);
    assert_eq!(d.sections[0].title, "Billing");
    assert_eq!(d.sections[0].entities, [DirectoryEntity::Organization]);
}

/// A manifest without the table keeps the bytes it always had when it is written again: the
/// digest an installed plugin was approved with does not move.
#[test]
fn a_manifest_without_declarations_is_written_as_before() {
    let m = good("native");
    assert!(m.provides.directory.is_empty());
    let out = serde_json::to_value(&m).unwrap();
    assert!(out["provides"].get("directory").is_none(), "{out}");
}

#[test]
fn every_key_starts_with_the_plugin_id() {
    for name in [
        "directory-foreign-kind",
        "directory-foreign-attribute",
        "directory-foreign-section",
    ] {
        let (rule, text) = broken(name);
        assert_eq!(rule, DirectoryRule::Namespace, "{name}: {text}");
        assert!(text.contains("acme-"), "{text}");
    }
}

#[test]
fn a_declaring_plugin_depends_on_the_directory() {
    assert_eq!(broken("directory-no-edge").0, DirectoryRule::Edge);
    // A section is an extension of the Directory's extension point, so it names it.
    let (rule, text) = broken("directory-section-not-extended");
    assert_eq!(rule, DirectoryRule::Edge);
    assert!(text.contains("directory.entity.section"), "{text}");
}

/// Identifiers are asserted and sections are built by code inside the server; a service writes
/// fields over the API.
#[test]
fn a_service_plugin_declares_attributes_only() {
    assert_eq!(
        good("directory-service").provides.directory.attributes[0].key,
        "acme-survey.score"
    );
    assert_eq!(broken("directory-kind-on-service").0, DirectoryRule::Tier);
}

#[test]
fn a_data_class_is_one_the_plugin_asks_for() {
    assert_eq!(
        broken("directory-class-not-requested").0,
        DirectoryRule::DataClass
    );
}

#[test]
fn malformed_declarations_are_refused() {
    for name in [
        "directory-duplicate-key",
        "directory-select-without-choices",
        "directory-format-without-part",
        // An account has no record of its own: its fields are shown with its organization.
        "directory-section-on-account",
    ] {
        assert_eq!(broken(name).0, DirectoryRule::Shape, "{name}");
    }
}

#[test]
fn a_value_format_matches_whole_values() {
    let f = ValueFormat::parse("<source>:<customer>").unwrap();
    assert!(f.matches("quince:cus_0001"));
    assert!(f.matches("quince:a:b"), "the last part takes the rest");
    for bad in ["", "quince", ":cus_0001", "quince:"] {
        assert!(!f.matches(bad), "{bad:?}");
    }
    let f = ValueFormat::parse("usr_<id>").unwrap();
    assert!(f.matches("usr_1") && !f.matches("1") && !f.matches("usr_"));
    for bad in ["", "plain", "<a><b>", "<a", "a>", "<>", "<A>"] {
        assert!(ValueFormat::parse(bad).is_none(), "{bad:?}");
    }
}
