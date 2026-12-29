//! `provides.directory`: the identifiers, fields and sections a plugin adds to people,
//! organizations and accounts (ADR-0126 section 7).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use wrapt_plugin_sdk::directory::{
    AttributeType, CreatedRecord, DirectoryEntity, DirectoryRule, LawfulBasis, ValueFormat,
};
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

/// A source says what it creates, what it starts keeping, why and on what basis: an administrator
/// confirms these words before it is switched on.
#[test]
fn a_plugin_declares_creation_sources_with_their_statement() {
    let m = good("directory-sources");
    let [customers, contacts] = m.provides.directory.sources.as_slice() else {
        panic!("two sources")
    };
    assert_eq!(customers.id, "acme-billing.paying_customers");
    assert_eq!(customers.creates, CreatedRecord::Organization);
    assert_eq!(customers.label, "Paying customers");
    assert_eq!(customers.collects, ["Company name", "Company domain"]);
    assert_eq!(customers.lawful_basis, LawfulBasis::LegitimateInterest);
    assert_eq!(customers.data_class, "revenue");
    assert!(customers.backfill);
    assert_eq!(contacts.creates, CreatedRecord::Person);
    assert!(
        !contacts.backfill,
        "adding earlier ones is offered only when declared"
    );
    // A source holds no values: the lock has no key for it.
    assert!(m.provides.directory.key_types().is_empty());
}

/// Every source starts switched off; a manifest that names a default is refused by name, whatever
/// the value.
#[test]
fn a_source_has_no_default() {
    let (rule, text) = broken("directory-source-default");
    assert_eq!(rule, DirectoryRule::SourceDefault, "{text}");
    assert!(text.contains("acme-billing.paying_customers"), "{text}");
}

#[test]
fn a_source_follows_the_rules_of_the_other_declarations() {
    for (name, rule) in [
        ("directory-foreign-source", DirectoryRule::Namespace),
        ("directory-source-on-service", DirectoryRule::Tier),
        (
            "directory-source-class-not-requested",
            DirectoryRule::DataClass,
        ),
        ("directory-source-blank-description", DirectoryRule::Shape),
        ("directory-source-collects-nothing", DirectoryRule::Shape),
    ] {
        let (found, text) = broken(name);
        assert_eq!(found, rule, "{name}: {text}");
    }
    for name in [
        "directory-source-unknown-basis",
        "directory-source-without-purpose",
        "directory-source-without-class",
        "directory-source-creates-accounts",
    ] {
        manifest::read(fixture("bad", name)).expect_err(name);
    }
}

/// The version of a statement changes with every word an administrator confirms, and not with
/// the name of the switch.
#[test]
fn the_statement_version_covers_what_is_confirmed() {
    let source = good("directory-sources").provides.directory.sources[0].clone();
    let version = source.statement_version();
    assert_eq!(version.len(), 32);
    let mut relabelled = source.clone();
    relabelled.label = "Customers who pay".to_owned();
    assert_eq!(relabelled.statement_version(), version);
    let changes: [fn(&mut wrapt_plugin_sdk::directory::CreationSource); 6] = [
        |s| s.creates = CreatedRecord::Person,
        |s| s.description.push('.'),
        |s| s.collects.push("Country".to_owned()),
        |s| s.purpose.push('.'),
        |s| s.lawful_basis = LawfulBasis::Consent,
        |s| s.data_class = "crm.pii".to_owned(),
    ];
    for change in changes {
        let mut other = source.clone();
        change(&mut other);
        assert_ne!(other.statement_version(), version, "{other:?}");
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
