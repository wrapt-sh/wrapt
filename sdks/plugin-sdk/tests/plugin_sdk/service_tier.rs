//! PL8 T1: the service-tier manifest rules (plan D1, amendments A3, A4, A6).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_plugin_sdk::manifest::{self, ManifestError, Permissions};
use wrapt_plugin_sdk::marketplace::{
    normalize_endpoint, permission_diff, permission_diff_with_endpoint, plan_digest,
    plan_digest_with_endpoint,
};

fn base() -> Value {
    serde_json::from_str(include_str!("../fixtures/good/service-full.json")).unwrap()
}

fn parse(v: &Value) -> Result<manifest::Manifest, ManifestError> {
    manifest::parse(&v.to_string())
}

fn refused(v: &Value) -> String {
    parse(v).expect_err("must be refused").to_string()
}

#[test]
fn full_service_manifest_parses() {
    let m = parse(&base()).unwrap();
    let s = m.service.unwrap();
    assert_eq!(s.image.as_deref(), Some("registry.example/acme/sync:1.3.0"));
    assert_eq!(s.command, ["/app/sync", "--serve"]);
    assert_eq!(s.panels[0].id, "overview");
    assert_eq!(m.permissions.data_collections[0].name, "state");
    assert_eq!(m.permissions.data_collections[0].data_class, "internal");
}

#[test]
fn service_tier_needs_a_service_block() {
    let mut v = base();
    v.as_object_mut().unwrap().remove("service");
    assert!(matches!(parse(&v), Err(ManifestError::ServiceBlockMissing)));
}

#[test]
fn endpoint_rules() {
    for bad in [
        "ftp://x.example",
        "http://u:p@x.example",
        "http://x.example/a?b=1",
        "http://x.example/a#f",
        "http://",
        "x.example",
        "http://x.example:99999",
        "http://x.example:port",
    ] {
        let mut v = base();
        v["service"]["endpoint"] = json!(bad);
        assert!(
            matches!(parse(&v), Err(ManifestError::BadServiceEndpoint(_))),
            "{bad}"
        );
    }
    for ok in [
        "http://x.example",
        "https://x.example:8443/a/b",
        "http://[::1]:80",
    ] {
        let mut v = base();
        v["service"]["endpoint"] = json!(ok);
        parse(&v).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
}

#[test]
fn paths_must_start_with_a_slash() {
    for field in ["health", "mcp", "webhooks"] {
        let mut v = base();
        v["service"][field] = json!("nope");
        assert!(refused(&v).contains(field), "{field}");
    }
    let mut v = base();
    v["service"]["panels"][0]["path"] = json!("nope");
    assert!(refused(&v).contains("panels"));
}

#[test]
fn panels_need_unique_ids_and_titles() {
    let mut v = base();
    v["service"]["panels"] = json!([
        {"id": "a", "title": "A", "path": "/a"},
        {"id": "a", "title": "B", "path": "/b"}
    ]);
    assert!(refused(&v).contains("panel"));
    let mut v = base();
    v["service"]["panels"][0]["title"] = json!(" ");
    assert!(refused(&v).contains("panel"));
}

#[test]
fn a_service_may_not_hold_plugin_admin_or_apply_scopes() {
    for scope in [
        "plugins:admin",
        "plugins:read",
        "admin",
        "notes:admin",
        "review:apply",
    ] {
        let mut v = base();
        v["permissions"]["scopes"] = json!(["notes:read", scope]);
        assert!(
            matches!(parse(&v), Err(ManifestError::ServiceScopeForbidden(_))),
            "{scope}"
        );
    }
}

#[test]
fn native_only_permissions_are_refused() {
    for (field, value) in [
        ("review_handlers", "x.y"),
        ("jobs", "acme_sync.job"),
        ("search_providers", "acme"),
        ("toolsets", "acme.read"),
    ] {
        let mut v = base();
        v["permissions"][field] = json!([value]);
        assert!(
            matches!(parse(&v), Err(ManifestError::ServiceNativeOnly(f)) if f == field),
            "{field}"
        );
    }
}

#[test]
fn events_publish_stay_in_the_plugin_namespace() {
    let mut v = base();
    v["permissions"]["events_publish"] = json!(["notes.page.updated"]);
    assert!(matches!(
        parse(&v),
        Err(ManifestError::ServiceEventNamespace { .. })
    ));
    v["permissions"]["events_publish"] = json!(["acme-sync.run.finished"]);
    assert!(parse(&v).is_err(), "hyphen form is not the namespace");
    v["permissions"]["events_publish"] = json!(["acme_sync."]);
    assert!(parse(&v).is_err(), "namespace alone is not an event type");
}

#[test]
fn mcp_tools_are_dotted_names_of_the_plugin() {
    let mut v = base();
    v["permissions"]["mcp_tools"] = json!(["run"]);
    assert!(matches!(parse(&v), Err(ManifestError::ServiceToolName(_))));
    v["permissions"]["mcp_tools"] = json!(["other.run"]);
    assert!(matches!(parse(&v), Err(ManifestError::ServiceToolName(_))));
    v["permissions"]["mcp_tools"] = json!(["acme-sync.run", "acme_sync.stop"]);
    parse(&v).unwrap();
}

#[test]
fn data_collections_are_checked() {
    for (name, class) in [("Bad Name", "internal"), ("", "internal"), ("x", " ")] {
        let mut v = base();
        v["permissions"]["data_collections"] = json!([{"name": name, "data_class": class}]);
        assert!(
            matches!(parse(&v), Err(ManifestError::BadDataCollection(_))),
            "{name:?}/{class:?}"
        );
    }
    let mut v = base();
    v["permissions"]["data_collections"] = json!([
        {"name": "a", "data_class": "internal"},
        {"name": "a", "data_class": "internal"}
    ]);
    assert!(matches!(
        parse(&v),
        Err(ManifestError::BadDataCollection(_))
    ));
}

#[test]
fn runner_contributions_stay_as_built() {
    for name in ["runner", "runner-no-table"] {
        let text = std::fs::read_to_string(format!(
            "{}/tests/fixtures/good/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        let m = manifest::parse(&text).unwrap();
        assert!(m.service.is_none(), "{name}");
    }
    // A runner with a service block is not held to the HTTP-service rules.
    let mut v: Value = serde_json::from_str(include_str!("../fixtures/good/runner.json")).unwrap();
    v["service"] = json!({"endpoint": "http://x.example"});
    v["permissions"] = json!({"scopes": ["plugins:admin"], "jobs": ["x.y"]});
    parse(&v).unwrap();
}

// A6 ------------------------------------------------------------------------------------

#[test]
fn endpoints_normalize() {
    assert_eq!(
        normalize_endpoint("HTTP://Sync.Example:80/api/").unwrap(),
        "http://sync.example:80/api"
    );
    assert_eq!(
        normalize_endpoint("https://sync.example").unwrap(),
        "https://sync.example:443"
    );
    assert_eq!(
        normalize_endpoint("https://sync.example:443/").unwrap(),
        normalize_endpoint("https://SYNC.example").unwrap()
    );
    assert_ne!(
        normalize_endpoint("http://sync.example").unwrap(),
        normalize_endpoint("https://sync.example").unwrap()
    );
    assert!(normalize_endpoint("not a url").is_none());
}

fn perms() -> Permissions {
    Permissions {
        scopes: vec!["notes:read".into()],
        ..Permissions::default()
    }
}

#[test]
fn an_endpoint_change_is_a_widening() {
    let p = perms();
    let old = Some("http://sync.example:8080/api");
    for new in [
        "http://other.example:8080/api",
        "http://sync.example:9090/api",
        "https://sync.example:8080/api",
        "http://sync.example:8080/v2",
    ] {
        let d = permission_diff_with_endpoint(Some(&p), old, &p, Some(new));
        assert!(d.widened(), "{new}");
        assert!(!d.is_empty());
        assert!(d.endpoint.is_some());
    }
    for same in [
        "HTTP://SYNC.example:8080/api/",
        "http://sync.example:8080/api",
    ] {
        let d = permission_diff_with_endpoint(Some(&p), old, &p, Some(same));
        assert!(!d.widened() && d.is_empty(), "{same}");
    }
    // First install: the endpoint is new.
    assert!(permission_diff_with_endpoint(None, None, &p, old).widened());
    // The old API is unchanged.
    assert!(!permission_diff(Some(&p), &p).widened());
}

#[test]
fn the_digest_covers_the_endpoint_and_stays_stable_without_one() {
    let p = perms();
    let a = plan_digest("x", "1.0.0", "c", "h", &p);
    assert_eq!(
        a,
        plan_digest_with_endpoint("x", "1.0.0", "c", "h", &p, None)
    );
    let b = plan_digest_with_endpoint("x", "1.0.0", "c", "h", &p, Some("http://sync.example:8080"));
    let c = plan_digest_with_endpoint("x", "1.0.0", "c", "h", &p, Some("http://sync.example:8081"));
    let d = plan_digest_with_endpoint(
        "x",
        "1.0.0",
        "c",
        "h",
        &p,
        Some("HTTP://sync.example:8080/"),
    );
    assert_ne!(a, b);
    assert_ne!(b, c);
    assert_eq!(b, d);
}

#[test]
fn data_collections_are_part_of_the_diff_and_digest() {
    let old = perms();
    let mut new = perms();
    new.data_collections.push(manifest::DataCollection {
        name: "state".into(),
        data_class: "internal".into(),
    });
    let d = permission_diff(Some(&old), &new);
    assert!(d.widened());
    assert_eq!(d.lists["data_collections"].added, ["state:internal"]);
    assert_ne!(
        plan_digest("x", "1", "c", "h", &old),
        plan_digest("x", "1", "c", "h", &new)
    );
    // A class change is a widening: the new pair is added.
    let mut other = new.clone();
    other.data_collections[0].data_class = "restricted".into();
    assert!(permission_diff(Some(&new), &other).widened());
}

#[test]
fn mcp_tools_take_a_plain_name_or_an_object_with_access() {
    use wrapt_plugin_sdk::manifest::ToolAccess;
    let mut v = base();
    v["permissions"]["mcp_tools"] = json!([
        "acme-sync.plain",
        {"name": "acme-sync.look", "access": "read"},
        {"name": "acme-sync.change", "access": "write"},
        {"name": "acme-sync.default"}
    ]);
    let m = parse(&v).unwrap();
    let t = &m.permissions.mcp_tools;
    assert_eq!(t[0].name, "acme-sync.plain");
    // a plain name is a write tool: the safe default
    assert_eq!(t[0].access, ToolAccess::Write);
    assert_eq!(t[1].access, ToolAccess::Read);
    assert_eq!(t[2].access, ToolAccess::Write);
    assert_eq!(t[3].access, ToolAccess::Write);
    // read-only entries keep the object form on the way out, write entries stay plain strings
    let out = serde_json::to_value(&m.permissions).unwrap();
    assert_eq!(
        out["mcp_tools"],
        json!([
            "acme-sync.plain",
            {"name": "acme-sync.look", "access": "read"},
            "acme-sync.change",
            "acme-sync.default"
        ])
    );
}

#[test]
fn mcp_tool_objects_are_checked() {
    let mut v = base();
    v["permissions"]["mcp_tools"] = json!([{"name": "acme-sync.x", "access": "admin"}]);
    assert!(parse(&v).is_err());
    v["permissions"]["mcp_tools"] = json!([{"name": "acme-sync.x", "extra": 1}]);
    assert!(parse(&v).is_err());
    v["permissions"]["mcp_tools"] = json!([{"name": "other.x", "access": "read"}]);
    assert!(matches!(parse(&v), Err(ManifestError::ServiceToolName(_))));
}

#[test]
fn the_schema_accepts_the_object_form_too() {
    let schema: serde_json::Value = serde_json::from_str(wrapt_plugin_sdk::SCHEMA_JSON).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let mut v = base();
    v["permissions"]["mcp_tools"] =
        json!(["acme-sync.a", {"name": "acme-sync.b", "access": "read"}]);
    assert!(validator.is_valid(&v));
    v["permissions"]["mcp_tools"] = json!([{"name": "acme-sync.b", "access": "admin"}]);
    assert!(!validator.is_valid(&v));
}
