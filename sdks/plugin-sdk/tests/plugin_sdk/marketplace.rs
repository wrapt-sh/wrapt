//! The marketplace parser, version choice, permission diff and plan digest (ADR-0115 section 5).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use semver::Version;
use wrapt_plugin_sdk::PLUGIN_API;
use wrapt_plugin_sdk::manifest::Permissions;
use wrapt_plugin_sdk::marketplace::{
    self, FILE_NAME, INDEX_NAMESPACE, Marketplace, SIGNATURE_FILE_NAME, permission_diff,
    plan_digest,
};
use wrapt_plugin_sdk::refusal::Refusal;

fn text(dir: &str, name: &str) -> String {
    fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/marketplace")
            .join(dir)
            .join(format!("{name}.json")),
    )
    .unwrap()
}

fn good(name: &str) -> Marketplace {
    marketplace::parse(&text("good", name)).unwrap()
}

fn bad(dir: &str, name: &str) -> (String, String) {
    match marketplace::parse(&text(dir, name)).expect_err(name) {
        Refusal::IndexInvalid { pointer, message } => (pointer, message),
        other => panic!("{name}: {other:?}"),
    }
}

fn core(v: &str) -> Version {
    Version::parse(v).unwrap()
}

#[test]
fn names() {
    assert_eq!(FILE_NAME, "wrapt-marketplace.json");
    assert_eq!(SIGNATURE_FILE_NAME, "wrapt-marketplace.json.sig");
    assert_eq!(INDEX_NAMESPACE, "wrapt-marketplace");
}

#[test]
fn full_index_parses() {
    let m = good("full");
    assert_eq!(m.marketplace.id, "example-community");
    assert_eq!(m.marketplace.keys.len(), 2);
    assert_eq!(m.plugins.len(), 3);
    let docs = m.plugin("notes-docs-look").unwrap();
    assert_eq!(docs.versions.len(), 3);
    assert!(docs.versions[1].yanked);
    assert_eq!(m.plugin("acme-helpdesk").unwrap().prefixes, ["HD", "TKT"]);
    assert!(m.plugin("nope").is_none());
}

#[test]
fn minimal_and_monorepo_indexes_parse() {
    let m = good("minimal");
    assert!(m.marketplace.keys.is_empty());
    assert_eq!(m.plugins[0].subdir, "");
    assert!(m.plugins[0].versions[0].tag.is_some());
    let mono = good("monorepo-subdir");
    assert_eq!(mono.plugins[0].subdir, "packs/acme-pack");
    assert!(mono.plugins[0].versions[0].tag.is_none());
}

#[test]
fn semantic_errors_name_the_pointer() {
    assert_eq!(
        bad("bad/semantic", "reserved-marketplace-id").0,
        "/marketplace/id"
    );
    assert_eq!(
        bad("bad/semantic", "duplicate-plugin-id").0,
        "/plugins/1/id"
    );
    assert_eq!(
        bad("bad/semantic", "duplicate-version").0,
        "/plugins/0/versions/1/version"
    );
    assert_eq!(
        bad("bad/semantic", "tag-not-v-version").0,
        "/plugins/0/versions/0/tag"
    );
    assert_eq!(
        bad("bad/semantic", "tag-wrong-version").0,
        "/plugins/0/versions/0/tag"
    );
    assert_eq!(
        bad("bad/semantic", "prefix-collision").0,
        "/plugins/1/prefixes/0"
    );
    assert_eq!(
        bad("bad/semantic", "prefix-twice-in-one-plugin").0,
        "/plugins/0/prefixes/1"
    );
}

#[test]
fn subdir_and_key_and_hex_errors_name_the_pointer() {
    // Schema-level rules are enforced by the parser too (serde or the semantic pass).
    for name in [
        "subdir-dotdot",
        "subdir-dotdot-inside",
        "subdir-leading-slash",
    ] {
        assert_eq!(bad("bad/schema", name).0, "/plugins/0/subdir", "{name}");
    }
    assert_eq!(bad("bad/schema", "bad-key-shape").0, "/marketplace/keys/0");
    assert_eq!(
        bad("bad/schema", "commit-not-40-hex").0,
        "/plugins/0/versions/0/commit"
    );
    assert_eq!(
        bad("bad/schema", "sha256-not-64-hex").0,
        "/plugins/0/versions/0/sha256"
    );
}

#[test]
fn limits_of_d13() {
    let k = |n: usize| format!("{n:040x}");
    let ver = |v: &str| {
        serde_json::json!({"version": v, "commit": k(1), "sha256": "a".repeat(64),
            "compat": {"wrapt": "*", "plugin_api": "1"}})
    };
    let plugin = |id: String, versions: Vec<serde_json::Value>| {
        serde_json::json!({"id": id, "repository": "https://git.example/x", "kind": "skin",
            "tier": "content", "license": "MIT", "versions": versions})
    };
    let doc = |plugins: Vec<serde_json::Value>| {
        serde_json::json!({"marketplace": {"id": "big", "name": "Big"}, "plugins": plugins})
            .to_string()
    };
    let plugins: Vec<_> = (0..500)
        .map(|i| plugin(format!("p{i}"), vec![ver("1.0.0")]))
        .collect();
    marketplace::parse(&doc(plugins.clone())).unwrap();
    let mut too_many = plugins;
    too_many.push(plugin("p500".into(), vec![ver("1.0.0")]));
    let Refusal::IndexInvalid { pointer, .. } = marketplace::parse(&doc(too_many)).unwrap_err()
    else {
        panic!("not invalid")
    };
    assert_eq!(pointer, "/plugins");

    let versions: Vec<_> = (0..200).map(|i| ver(&format!("1.0.{i}"))).collect();
    marketplace::parse(&doc(vec![plugin("p".into(), versions.clone())])).unwrap();
    let mut too_many = versions;
    too_many.push(ver("1.0.200"));
    let Refusal::IndexInvalid { pointer, .. } =
        marketplace::parse(&doc(vec![plugin("p".into(), too_many)])).unwrap_err()
    else {
        panic!("not invalid")
    };
    assert_eq!(pointer, "/plugins/0/versions");

    let huge = format!(
        "{{\"marketplace\":{{\"id\":\"a\",\"name\":\"{}\"}},\"plugins\":[]}}",
        "x".repeat(2 * 1024 * 1024)
    );
    assert!(matches!(
        marketplace::parse(&huge),
        Err(Refusal::IndexInvalid { .. })
    ));
}

#[test]
fn not_json_is_index_invalid() {
    let r = marketplace::parse("not json").unwrap_err();
    assert_eq!(r.code(), "index_invalid");
}

// choose_version -------------------------------------------------------------------------

#[test]
fn chooses_the_highest_compatible_version_that_is_no_test_version() {
    let m = good("full");
    let e = m.plugin("notes-docs-look").unwrap();
    // 1.2.0 ok; 1.1.0 yanked; 2.0.0-rc.1 needs core >=2.0.0-0.
    let v = marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, None).unwrap();
    assert_eq!(v.version, core("1.2.0"));
    // The test version is for whoever names it, also on a test version of Wrapt.
    let choose = |v| marketplace::choose_version(e, &core("2.0.0-rc.2"), PLUGIN_API, v);
    assert_eq!(choose(None).unwrap_err().code(), "version_incompatible");
    let v = choose(Some("2.0.0-rc.1")).unwrap();
    assert_eq!(v.version, core("2.0.0-rc.1"));
}

#[test]
fn explicit_versions_are_checked() {
    let m = good("full");
    let e = m.plugin("notes-docs-look").unwrap();
    let v = marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, Some("1.2.0")).unwrap();
    assert_eq!(v.version, core("1.2.0"));
    let v = marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, Some("v1.2.0")).unwrap();
    assert_eq!(v.version, core("1.2.0"));
    let err =
        marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, Some("1.1.0")).unwrap_err();
    assert_eq!(err.code(), "version_yanked");
    let err =
        marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, Some("2.0.0-rc.1")).unwrap_err();
    assert_eq!(err.code(), "version_incompatible");
    let err =
        marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, Some("9.9.9")).unwrap_err();
    assert_eq!(err.code(), "version_not_found");
    let err = marketplace::choose_version(e, &core("1.4.0"), PLUGIN_API, Some("junk")).unwrap_err();
    assert_eq!(err.code(), "version_not_found");
}

#[test]
fn no_compatible_version_is_refused_and_plugin_api_must_equal() {
    let m = good("minimal");
    let e = &m.plugins[0];
    let err = marketplace::choose_version(e, &core("2.5.0"), PLUGIN_API, None).unwrap_err();
    assert_eq!(err.code(), "version_incompatible");
    let (id, version) = (&e.id, &e.versions[0].version);
    let sentence = format!("{id} {version} needs Wrapt >=1.0, <2. This is Wrapt 2.5.0.");
    assert_eq!(err.to_string(), sentence);
    let err = marketplace::choose_version(e, &core("1.5.0"), PLUGIN_API + 1, None).unwrap_err();
    assert_eq!(err.code(), "version_incompatible");
    assert_eq!(
        err.to_string(),
        format!(
            "{id} {version} needs version 1 of the plugin interface. This Wrapt has version 2."
        )
    );
    marketplace::choose_version(e, &core("1.5.0"), PLUGIN_API, None).unwrap();
}

#[test]
fn all_yanked_is_version_yanked() {
    let mut m = good("minimal");
    m.plugins[0].versions[0].yanked = true;
    let err =
        marketplace::choose_version(&m.plugins[0], &core("1.5.0"), PLUGIN_API, None).unwrap_err();
    assert_eq!(err.code(), "version_yanked");
}

// permission_diff and plan_digest --------------------------------------------------------

fn perms(scopes: &[&str], egress: &[&str]) -> Permissions {
    Permissions {
        scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
        egress: egress.iter().map(|s| (*s).to_string()).collect(),
        ..Permissions::default()
    }
}

/// Fewer scopes of a tool let more agents use it.
#[test]
fn an_administrator_approves_which_agents_may_use_a_tool() {
    let with = |scopes: serde_json::Value| -> Permissions {
        let mut tool = serde_json::json!({"name": "counters.get", "access": "read"});
        if !scopes.is_null() {
            tool["scopes"] = scopes;
        }
        serde_json::from_value(serde_json::json!({"mcp_tools": [tool]})).unwrap()
    };
    let all = with(serde_json::Value::Null);
    let two = with(serde_json::json!(["counters:read", "people:read"]));
    let one = with(serde_json::json!(["counters:read"]));
    for (old, new) in [(&all, &two), (&all, &one), (&two, &one), (&one, &two)] {
        let diff = permission_diff(Some(old), new);
        assert!(diff.widened(), "{diff:?}");
    }
    let asked = &permission_diff(Some(&two), &one).lists["mcp_tools"];
    assert_eq!(asked.added, ["counters.get:read with counters:read"]);
    let other_order = with(serde_json::json!(["people:read", "counters:read"]));
    assert!(permission_diff(Some(&two), &other_order).is_empty());
}

#[test]
fn install_diff_adds_everything() {
    let d = permission_diff(None, &perms(&["notes:read"], &["api.example"]));
    assert!(d.widened());
    assert_eq!(d.lists["scopes"].added, ["notes:read"]);
    assert_eq!(d.lists["egress"].added, ["api.example"]);
    let none = permission_diff(None, &Permissions::default());
    assert!(none.is_empty() && !none.widened());
}

#[test]
fn upgrade_diff_per_list() {
    let old = perms(&["notes:read", "tasks:read"], &["api.example"]);
    let new = perms(&["notes:read", "tasks:write"], &["api.example"]);
    let d = permission_diff(Some(&old), &new);
    assert_eq!(d.lists.len(), 1);
    assert_eq!(d.lists["scopes"].added, ["tasks:write"]);
    assert_eq!(d.lists["scopes"].removed, ["tasks:read"]);
    assert!(d.widened());
}

#[test]
fn narrowing_and_equal_do_not_widen() {
    let old = perms(&["notes:read", "tasks:read"], &["api.example"]);
    let d = permission_diff(Some(&old), &perms(&["notes:read"], &["api.example"]));
    assert!(!d.widened() && !d.is_empty());
    assert_eq!(d.lists["scopes"].removed, ["tasks:read"]);
    assert!(permission_diff(Some(&old), &old).is_empty());
}

#[test]
fn a_new_data_class_toolset_egress_or_secret_widens() {
    let base = Permissions::default();
    for p in [
        Permissions {
            data_classes: vec!["personal".into()],
            ..Permissions::default()
        },
        Permissions {
            toolsets: vec!["x.read".into()],
            ..Permissions::default()
        },
        Permissions {
            egress: vec!["h.example".into()],
            ..Permissions::default()
        },
        Permissions {
            secrets: vec!["TOKEN".into()],
            ..Permissions::default()
        },
    ] {
        assert!(permission_diff(Some(&base), &p).widened());
    }
}

#[test]
fn digest_is_stable_and_sensitive() {
    let p = perms(&["notes:read", "tasks:read"], &[]);
    let reordered = perms(&["tasks:read", "notes:read", "notes:read"], &[]);
    let c = "a".repeat(40);
    let h = "b".repeat(64);
    let d = plan_digest("acme", "1.0.0", &c, &h, &p);
    assert_eq!(d.len(), 64);
    assert!(d.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(d, plan_digest("acme", "1.0.0", &c, &h, &reordered));
    assert_ne!(d, plan_digest("acme", "1.0.1", &c, &h, &p));
    assert_ne!(d, plan_digest("acme2", "1.0.0", &c, &h, &p));
    assert_ne!(d, plan_digest("acme", "1.0.0", &"c".repeat(40), &h, &p));
    assert_ne!(d, plan_digest("acme", "1.0.0", &c, &"c".repeat(64), &p));
    assert_ne!(
        d,
        plan_digest("acme", "1.0.0", &c, &h, &perms(&["notes:read"], &[]))
    );
}

#[test]
fn digest_has_a_pinned_value() {
    // Canonical form: {"commit":..,"id":..,"permissions":{...sorted...},"sha256":..,"version":..}
    use sha2::{Digest, Sha256};
    let p = Permissions::default();
    let empty: Vec<String> = [
        "data_classes",
        "egress",
        "events_consume",
        "events_publish",
        "jobs",
        "mcp_tools",
        "review_handlers",
        "scopes",
        "search_providers",
        "secrets",
        "settings",
        "toolsets",
    ]
    .iter()
    .map(|k| format!("\"{k}\":[]"))
    .collect();
    let expected = format!(
        "{{\"commit\":\"c\",\"id\":\"i\",\"permissions\":{{{}}},\"sha256\":\"h\",\"version\":\"1.0.0\"}}",
        empty.join(",")
    );
    assert_eq!(
        plan_digest("i", "1.0.0", "c", "h", &p),
        format!("{:x}", Sha256::digest(expected.as_bytes()))
    );
}

#[test]
fn refusal_codes_are_stable() {
    let cases: Vec<(Refusal, &str)> = vec![
        (Refusal::IndexMissing, "index_missing"),
        (Refusal::IndexSignatureMissing, "index_signature_missing"),
        (Refusal::TagMissing("v1".into()), "tag_missing"),
        (Refusal::TagUnsigned("v1".into()), "tag_unsigned"),
        (
            Refusal::CommitMismatch {
                expected: "a".into(),
                actual: "b".into(),
            },
            "commit_mismatch",
        ),
        (Refusal::ArchiveTooLarge(1), "archive_too_large"),
        (Refusal::SourceNotAllowed("x".into()), "source_not_allowed"),
        (Refusal::FetchFailed("x".into()), "fetch_failed"),
        (Refusal::ToolMissing("git".into()), "tool_missing"),
    ];
    for (r, code) in cases {
        assert_eq!(r.code(), code);
        assert!(!r.to_string().is_empty());
    }
}

#[test]
fn the_dependency_cycle_refusal_has_its_stable_code() {
    let r = Refusal::PluginDependencyCycle("a -> b -> a".to_owned());
    assert_eq!(r.code(), "plugin_dependency_cycle");
    assert!(r.to_string().contains("a -> b -> a"));
}
