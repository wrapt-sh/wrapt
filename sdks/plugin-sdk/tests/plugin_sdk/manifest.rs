//! The typed parser against the fixtures (ADR-0115 section 4).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use wrapt_plugin_sdk::manifest::{self, Kind, ManifestError, Options, Tier};

fn fixture(dir: &str, name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
        .join(format!("{name}.json"))
}

fn bad(name: &str) -> ManifestError {
    manifest::read(fixture("bad", name)).expect_err(name)
}

fn bad_text(name: &str) -> String {
    bad(name).to_string()
}

#[test]
fn good_native_manifest_parses_with_every_field() {
    let m = manifest::read(fixture("good", "native")).unwrap();
    assert_eq!(m.plugin.id, "acme-helpdesk");
    assert_eq!(m.plugin.kind, Kind::Module);
    assert_eq!(m.plugin.tier, Tier::Native);
    assert_eq!(m.plugin.version.to_string(), "1.2.0");
    assert!(!m.plugin.removable);
    assert!(!m.plugin.core);
    assert!(m.dependencies.requires.contains_key("notes"));
    assert!(m.dependencies.optional.contains_key("tasks"));
    assert_eq!(m.extends["notes"].point, "notes.skin");
    assert_eq!(m.provides.extension_points[0].id, "helpdesk.panel");
    let native = m.native.as_ref().unwrap();
    assert_eq!(native.schema.as_deref(), Some("acme_helpdesk"));
    assert_eq!(native.key_prefixes, ["HD", "TKT"]);
    assert_eq!(m.permissions.mcp_tools, ["helpdesk_list_tickets"]);
    assert_eq!(m.permissions.toolsets, ["helpdesk.read"]);
    assert_eq!(m.permissions.search_providers, ["helpdesk"]);
    assert_eq!(m.permissions.review_handlers, ["helpdesk.ticket"]);
}

#[test]
fn minimal_manifest_gets_defaults() {
    let m = manifest::read(fixture("good", "native-minimal")).unwrap();
    assert!(m.native.is_none() && m.service.is_none() && m.content.is_none());
    assert!(m.dependencies.requires.is_empty());
    assert!(m.permissions.scopes.is_empty());
    assert!(m.extends.is_empty());
}

#[test]
fn good_service_and_content_manifests_parse() {
    let s = manifest::read(fixture("good", "service")).unwrap();
    assert_eq!(s.plugin.tier, Tier::Service);
    assert_eq!(s.service.unwrap().health.as_deref(), Some("/healthz"));
    let c = manifest::read(fixture("good", "content")).unwrap();
    assert_eq!(c.plugin.kind, Kind::SkillPack);
    assert_eq!(c.content.unwrap().skills, ["skills/*"]);
}

#[test]
fn parse_and_read_agree() {
    let path = fixture("good", "native");
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        manifest::parse(&text).unwrap(),
        manifest::read(&path).unwrap()
    );
}

#[test]
fn read_reports_a_missing_file() {
    let err = manifest::read(fixture("good", "does-not-exist")).unwrap_err();
    assert!(matches!(err, ManifestError::Io { .. }), "{err}");
}

#[test]
fn first_party_ids_need_the_flag() {
    for name in ["notes-docs-look", "threads"] {
        let path = fixture("first-party", name);
        assert!(
            matches!(manifest::read(&path), Err(ManifestError::ReservedId(_))),
            "{name} must be refused without first_party"
        );
        let m = manifest::read_with(&path, &Options { first_party: true }).unwrap();
        assert_eq!(m.plugin.id, name);
    }
    let threads = manifest::read_with(
        fixture("first-party", "threads"),
        &Options { first_party: true },
    )
    .unwrap();
    assert!(threads.plugin.core);
    assert_eq!(
        threads.native.unwrap().legacy_module.as_deref(),
        Some("threads")
    );
}

#[test]
fn reserved_ids_are_refused_for_third_parties() {
    assert!(matches!(bad("reserved-id"), ManifestError::ReservedId(id) if id == "notes"));
    assert!(matches!(bad("reserved-id-wrapt"), ManifestError::ReservedId(id) if id == "wrapt"));
    // The flag lifts the reservation.
    let m = manifest::read_with(
        fixture("bad", "reserved-id"),
        &Options { first_party: true },
    )
    .unwrap();
    assert_eq!(m.plugin.id, "notes");
}

/// One of our plugins may come as a package of its own, from us; Wrapt itself never does.
#[test]
fn only_a_package_of_ours_may_have_the_id_of_one_of_our_plugins() {
    let named = |id: &str, first_party: bool, core: bool| {
        let mut m: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../crates/plugins/counters/package/wrapt-plugin.json"
        ))
        .unwrap();
        m["plugin"]["id"] = id.into();
        m["plugin"]["core"] = core.into();
        m["permissions"] = serde_json::json!({});
        manifest::parse_with(&m.to_string(), &Options { first_party })
    };
    assert_eq!(named("tasks", true, false).unwrap().plugin.id, "tasks");
    for (id, first_party) in
        std::iter::once(("tasks", false)).chain(manifest::CORE_IDS.iter().map(|id| (*id, true)))
    {
        assert!(
            matches!(
                named(id, first_party, false),
                Err(ManifestError::ReservedId(_))
            ),
            "{id}"
        );
    }
    let core = named("tasks", true, true);
    assert!(matches!(core, Err(ManifestError::CoreNotAllowed)));
}

#[test]
fn bad_ids_are_named() {
    assert!(bad_text("missing-id").contains("missing field `id`"));
    assert!(matches!(bad("uppercase-id"), ManifestError::InvalidId(_)));
}

#[test]
fn bad_versions_kinds_and_tiers_are_refused() {
    assert!(
        bad_text("bad-semver").contains("version"),
        "{}",
        bad_text("bad-semver")
    );
    assert!(bad_text("unknown-tier").contains("unknown variant `wasm`"));
    assert!(bad_text("unknown-kind").contains("unknown variant `gadget`"));
    assert!(matches!(
        bad("bad-plugin-api"),
        ManifestError::BadPluginApi(_)
    ));
}

#[test]
fn blocks_must_match_the_tier() {
    assert!(matches!(
        bad("native-block-on-content"),
        ManifestError::BlockNotAllowed {
            block: "native",
            tier: Tier::Content,
            ..
        }
    ));
    assert!(matches!(
        bad("native-block-on-service"),
        ManifestError::BlockNotAllowed {
            block: "native",
            tier: Tier::Service,
            ..
        }
    ));
    assert!(matches!(
        bad("service-block-on-content"),
        ManifestError::BlockNotAllowed {
            block: "service",
            tier: Tier::Content,
            ..
        }
    ));
}

#[test]
fn key_prefixes_are_one_to_four_capitals() {
    assert!(matches!(bad("bad-key-prefix"), ManifestError::BadKeyPrefix(p) if p == "hd"));
    assert!(matches!(
        bad("key-prefix-too-long"),
        ManifestError::BadKeyPrefix(_)
    ));
    let dup = std::fs::read_to_string(fixture("good", "native"))
        .unwrap()
        .replace("\"TKT\"", "\"HD\"");
    assert!(matches!(
        manifest::parse(&dup),
        Err(ManifestError::DuplicateKeyPrefix(p)) if p == "HD"
    ));
}

#[test]
fn unknown_fields_are_denied() {
    assert!(bad_text("unknown-top-level-field").contains("unknown field `foo`"));
    assert!(bad_text("unknown-plugin-field").contains("unknown field `colour`"));
    assert!(bad_text("extension-unknown-field").contains("unknown field `extra`"));
}

#[test]
fn ranges_must_parse() {
    assert!(matches!(bad("bad-requires-range"), ManifestError::Parse(_)));
    assert!(matches!(bad("bad-compat-range"), ManifestError::Parse(_)));
}

#[test]
fn an_extension_of_an_unknown_shape_is_refused() {
    assert!(matches!(
        bad("extension-unknown-shape"),
        ManifestError::Parse(_)
    ));
}

#[test]
fn required_sections_and_list_types_are_enforced() {
    assert!(bad_text("missing-compat").contains("missing field `compat`"));
    assert!(matches!(bad("scopes-not-a-list"), ManifestError::Parse(_)));
}

#[test]
fn a_schema_pointer_is_accepted_and_has_no_meaning() {
    let with = manifest::read(fixture("good", "with-schema")).unwrap();
    assert_eq!(
        with.schema.as_deref(),
        Some("https://schemas.wrapt.example/wrapt-plugin.schema.json")
    );
    let mut without = with.clone();
    without.schema = None;
    assert_eq!(
        without,
        manifest::read(fixture("good", "native-minimal")).unwrap()
    );
}

#[test]
fn only_a_first_party_manifest_may_declare_itself_core() {
    let text = std::fs::read_to_string(fixture("good", "native-minimal")).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
    value["plugin"]["core"] = serde_json::json!(true);
    let text = value.to_string();
    let err = manifest::parse(&text).unwrap_err();
    assert!(err.to_string().contains("/plugin/core"), "{err}");
}

#[test]
fn a_runner_manifest_parses_with_its_table() {
    let m = manifest::read(fixture("good", "runner")).unwrap();
    assert_eq!(m.plugin.kind, Kind::Runner);
    let r = m.runner.as_ref().unwrap();
    assert_eq!(r.id, "acme-sandbox");
    assert_eq!(r.binary, "bin/acme-runner");
    assert_eq!(r.args, ["--stdio"]);
    assert_eq!(
        r.config_schema.as_deref(),
        Some("schema/config.schema.json")
    );
    assert_eq!(r.capabilities.as_ref().unwrap()["isolation"], "vm");
}

#[test]
fn a_runner_kind_without_the_table_stays_valid() {
    let m = manifest::read(fixture("good", "runner-no-table")).unwrap();
    assert_eq!(m.plugin.kind, Kind::Runner);
    assert!(m.runner.is_none());
}

#[test]
fn the_runner_table_needs_kind_runner_and_tier_service() {
    assert!(matches!(
        bad("runner-block-on-module"),
        ManifestError::RunnerKindMismatch(Kind::Module)
    ));
    assert!(matches!(
        bad("runner-block-on-native-tier"),
        ManifestError::BlockNotAllowed {
            block: "runner",
            tier: Tier::Native,
            ..
        }
    ));
}

#[test]
fn runner_fields_are_checked() {
    assert!(matches!(
        bad("runner-bad-id"),
        ManifestError::BadRunnerId(_)
    ));
    assert!(matches!(
        bad("runner-absolute-binary"),
        ManifestError::BadRunnerPath {
            field: "binary",
            ..
        }
    ));
    assert!(matches!(
        bad("runner-dotdot-binary"),
        ManifestError::BadRunnerPath {
            field: "binary",
            ..
        }
    ));
    assert!(matches!(
        bad("runner-empty-arg"),
        ManifestError::Empty("runner.args entry")
    ));
    assert!(matches!(
        bad("runner-capabilities-not-object"),
        ManifestError::RunnerCapabilitiesNotObject
    ));
    assert!(bad_text("runner-unknown-field").contains("unknown field `colour`"));
}

#[test]
fn opt_in_is_for_connectors_only_and_defaults_to_false() {
    let m = manifest::read(fixture("good", "native-opt-in-connector")).unwrap();
    assert_eq!(m.plugin.kind, Kind::Connector);
    assert!(m.plugin.opt_in);
    // Absent means false, and a false value is not written back.
    let minimal = manifest::read(fixture("good", "native-minimal")).unwrap();
    assert!(!minimal.plugin.opt_in);
    assert!(
        !serde_json::to_value(&minimal)
            .unwrap()
            .to_string()
            .contains("opt_in")
    );
    let err = bad("opt-in-on-module");
    assert!(err.to_string().contains("/plugin/opt_in"), "{err}");
    // A first-party manifest follows the same rule.
    let text = std::fs::read_to_string(fixture("bad", "opt-in-on-module")).unwrap();
    assert!(manifest::parse_with(&text, &Options { first_party: true }).is_err());
}

fn first_party(name: &str) -> Result<manifest::Manifest, ManifestError> {
    let text = std::fs::read_to_string(fixture("first-party", name)).unwrap();
    manifest::parse_with(&text, &Options { first_party: true })
}

#[test]
fn foundation_parses_on_a_first_party_native_module() {
    let m = first_party("foundation").unwrap();
    assert_eq!(m.plugin.kind, Kind::Module);
    assert_eq!(m.plugin.tier, Tier::Native);
    assert!(m.plugin.foundation);
    // It is written back, and reads back the same.
    let out = serde_json::to_string(&m).unwrap();
    assert!(out.contains(r#""foundation":true"#), "{out}");
}

#[test]
fn an_old_manifest_without_foundation_parses_as_false_and_serializes_without_it() {
    let m = manifest::read(fixture("good", "native")).unwrap();
    assert!(!m.plugin.foundation);
    assert!(
        !serde_json::to_string(&m).unwrap().contains("foundation"),
        "a manifest without the field must serialize without it"
    );
}

#[test]
fn foundation_needs_a_native_module() {
    for name in [
        "foundation-on-content",
        "foundation-on-service",
        "foundation-on-connector",
    ] {
        assert!(
            matches!(bad(name), ManifestError::FoundationNotAllowed),
            "{name}"
        );
        // First-party manifests follow the same rule.
        let text = std::fs::read_to_string(fixture("bad", name)).unwrap();
        assert!(
            manifest::parse_with(&text, &Options { first_party: true }).is_err(),
            "{name}"
        );
    }
}

#[test]
fn foundation_is_refused_on_a_third_party_manifest_with_its_own_refusal() {
    let err = bad("foundation-third-party");
    assert!(
        matches!(err, ManifestError::FoundationNotFirstParty),
        "{err}"
    );
    assert!(err.to_string().contains("/plugin/foundation"), "{err}");
    let refusal = wrapt_plugin_sdk::refusal::Refusal::from_manifest_error(&err);
    assert_eq!(refusal.code(), "foundation_not_first_party");
}
