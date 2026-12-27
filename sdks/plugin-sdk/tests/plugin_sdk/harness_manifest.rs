//! The `harness` block of the manifest (PL6 plan sections 4.1, 4.2 and amendment A10).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_plugin_sdk::manifest::{self, ManifestError};
use wrapt_plugin_sdk::refusal::Refusal;

fn doc(kind: &str, tier: &str, harness: Option<Value>) -> Value {
    let mut m = json!({
        "plugin": {
            "id": "acme-harness", "name": "Acme harness", "version": "1.0.0",
            "kind": kind, "tier": tier, "license": "Apache-2.0"
        },
        "compat": {"wrapt": ">=1.0, <2", "plugin_api": "1"}
    });
    if let Some(h) = harness {
        m["harness"] = h;
    }
    m
}

fn parse(v: &Value) -> Result<manifest::Manifest, ManifestError> {
    manifest::parse(&v.to_string())
}

fn full() -> Value {
    json!({
        "repository": [{"key": "intent_start", "type": "bool", "description": "Run the intent step."}],
        "credentials": [{
            "id": "acme", "label": "Acme API key", "kind": "api_key", "level": "person",
            "env": {"ACME_API_TOKEN": "token", "ACME_API_URL": "url"}, "provider": "acme"
        }],
        "onboarding": [{
            "id": "acme", "title": "Connect Acme", "description": "Add your key.",
            "kind": "connection", "provider": "acme", "credential": "acme"
        }],
        "egress": [{"host": "api.acme.example", "credential": "acme", "header": "Authorization"},
                   {"host": "*.cdn.acme.example"}],
        "mcp_servers": [
            {"id": "acme", "command": "acme-mcp", "args": ["--stdio"],
             "env": {"ACME_API_TOKEN": {"credential": "acme", "field": "token"},
                     "ACME_REGION": {"literal": "eu"}}},
            {"id": "remote", "url": "https://mcp.acme.example/v1"}
        ],
        "hooks": [{"event": "SessionStart", "command": "acme-hook start"}],
        "steps": [{
            "id": "intent", "phase": "before_agent", "title": "Declare intent",
            "when": {"repository_key": "intent_start"}, "run": {"builtin": "acme_intent"}
        }, {
            "id": "setup", "phase": "after_fetch_repos", "title": "Set up",
            "run": {"argv": ["acme", "setup"]}, "timeout_secs": 30, "fatal": true
        }],
        "tools": [{
            "id": "acme-cli", "url": "https://dl.acme.example/acme-cli-1.2.0.tar.gz",
            "sha256": "a".repeat(64), "version": "1.2.0"
        }]
    })
}

#[test]
fn a_full_harness_block_parses_with_defaults() {
    let m = parse(&doc("harness", "content", Some(full()))).unwrap();
    let h = m.harness.unwrap();
    assert_eq!(h.steps.len(), 2);
    assert_eq!(h.steps[0].timeout_secs, 120);
    assert!(!h.steps[0].fatal);
    assert_eq!(h.steps[1].timeout_secs, 30);
    assert!(h.steps[1].fatal);
    assert_eq!(h.mcp_servers.len(), 2);
}

#[test]
fn a_harness_without_a_block_and_an_empty_block_are_fine() {
    parse(&doc("harness", "content", None)).unwrap();
    parse(&doc("harness", "content", Some(json!({})))).unwrap();
}

#[test]
fn kind_harness_requires_tier_content() {
    for tier in ["native", "service"] {
        let e = parse(&doc("harness", tier, None)).unwrap_err();
        assert!(
            matches!(e, ManifestError::HarnessKindTier(_)),
            "{tier}: {e}"
        );
        assert_eq!(e.refusal_code(), Some("harness_kind_tier"));
    }
}

#[test]
fn the_block_is_refused_on_another_kind() {
    let e = parse(&doc("skill-pack", "content", Some(json!({})))).unwrap_err();
    assert!(matches!(e, ManifestError::HarnessBlockKind(_)), "{e}");
}

#[test]
fn unknown_keys_are_refused_at_every_level() {
    let mut h = full();
    h["extra"] = json!(1);
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["steps"][0]["extra"] = json!(1);
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn ids_are_lowercase_and_unique_per_collection_only() {
    // The same id in two collections is fine (A10).
    parse(&doc("harness", "content", Some(full()))).unwrap();
    for (coll, item) in [
        (
            "steps",
            json!({"id": "intent", "phase": "before_agent", "title": "x", "run": {"argv": ["a"]}}),
        ),
        ("mcp_servers", json!({"id": "acme", "command": "x"})),
        (
            "credentials",
            json!({"id": "acme", "label": "l", "kind": "api_key", "level": "person", "env": {}}),
        ),
        (
            "onboarding",
            json!({"id": "acme", "title": "t", "description": "d", "kind": "self_report"}),
        ),
        (
            "tools",
            json!({"id": "acme-cli", "url": "https://x.example/a", "sha256": "b".repeat(64), "version": "1"}),
        ),
        (
            "repository",
            json!({"key": "intent_start", "type": "string", "description": "d"}),
        ),
        ("egress", json!({"host": "api.acme.example"})),
        (
            "hooks",
            json!({"event": "SessionStart", "command": "acme-hook start"}),
        ),
    ] {
        let mut h = full();
        h[coll].as_array_mut().unwrap().push(item);
        let e = parse(&doc("harness", "content", Some(h))).unwrap_err();
        assert!(
            matches!(e, ManifestError::HarnessDuplicateId { .. }),
            "{coll}: {e}"
        );
        assert_eq!(e.refusal_code(), Some("harness_duplicate_id"));
    }
    // A hook with the same event and another command is not a duplicate.
    let mut h = full();
    h["hooks"]
        .as_array_mut()
        .unwrap()
        .push(json!({"event": "SessionStart", "command": "other"}));
    parse(&doc("harness", "content", Some(h))).unwrap();
}

#[test]
fn bad_ids_are_refused() {
    for id in ["Upper", "-lead", "has space", "", "under_score"] {
        let mut h = full();
        h["steps"][0]["id"] = json!(id);
        assert!(
            parse(&doc("harness", "content", Some(h))).is_err(),
            "{id:?}"
        );
    }
}

#[test]
fn an_mcp_server_has_exactly_one_of_command_or_url() {
    let mut h = full();
    h["mcp_servers"][0]["url"] = json!("https://x.example/mcp");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["mcp_servers"] = json!([{"id": "none"}]);
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["mcp_servers"] = json!([{"id": "bad", "url": "ftp://x.example"}]);
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn secret_literals_are_refused() {
    for (name, value) in [
        ("ACME_API_TOKEN", "short"),
        ("ACME_KEY", "x"),
        ("my_secret", "x"),
        ("ANYTHING", "ghp_1234567890abcdefghijklmnopqrstuvwxyz"),
        ("ANYTHING", "sk-Ab12Cd34Ef56Gh78Ij90Kl12Mn34"),
    ] {
        let mut h = full();
        h["mcp_servers"][0]["env"][name] = json!({"literal": value});
        let e = parse(&doc("harness", "content", Some(h))).unwrap_err();
        assert!(
            matches!(e, ManifestError::HarnessSecretLiteral { .. }),
            "{name}={value}: {e}"
        );
        assert_eq!(e.refusal_code(), Some("harness_secret_literal"));
    }
    // Plain words, URLs and short values pass.
    let mut h = full();
    h["mcp_servers"][0]["env"]["ACME_URL"] = json!({"literal": "https://api.acme.example/v1"});
    h["mcp_servers"][0]["env"]["MODE"] = json!({"literal": "production"});
    parse(&doc("harness", "content", Some(h))).unwrap();
}

#[test]
fn an_env_value_has_one_shape() {
    let mut h = full();
    h["mcp_servers"][0]["env"]["X"] = json!({"literal": "a", "credential": "acme", "field": "f"});
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["mcp_servers"][0]["env"]["X"] = json!("plain string");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn references_must_resolve() {
    let mut h = full();
    h["steps"][0]["when"]["repository_key"] = json!("nope");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["onboarding"][0]["credential"] = json!("nope");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["egress"][0]["credential"] = json!("nope");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["mcp_servers"][0]["env"]["ACME_API_TOKEN"]["credential"] = json!("nope");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn hook_events_are_limited_to_the_allowlist() {
    for ev in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "Notification",
        "Stop",
    ] {
        let mut h = full();
        h["hooks"][0]["event"] = json!(ev);
        parse(&doc("harness", "content", Some(h))).unwrap();
    }
    let mut h = full();
    h["hooks"][0]["event"] = json!("SessionEnd");
    let e = parse(&doc("harness", "content", Some(h))).unwrap_err();
    assert!(
        matches!(e, ManifestError::HarnessCommandNotAllowed { .. }),
        "{e}"
    );
    assert_eq!(e.refusal_code(), Some("harness_command_not_allowed"));
    let mut h = full();
    h["hooks"][0]["command"] = json!("  ");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn steps_have_bounds_and_one_run_shape() {
    let mut h = full();
    h["steps"][1]["timeout_secs"] = json!(601);
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["steps"][1]["timeout_secs"] = json!(0);
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["steps"][1]["run"] = json!({"argv": []});
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["steps"][1]["run"] = json!({"argv": ["a"], "builtin": "b"});
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["steps"][1]["phase"] = json!("during");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn credentials_egress_and_tools_are_checked() {
    let mut h = full();
    h["credentials"][0]["level"] = json!("team");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    let mut h = full();
    h["credentials"][0]["env"] = json!({"lower": "token"});
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
    for host in [
        "*",
        "a.*.example",
        "https://a.example",
        "a b.example",
        "x.*",
        "",
    ] {
        let mut h = full();
        h["egress"][0]["host"] = json!(host);
        assert!(
            parse(&doc("harness", "content", Some(h))).is_err(),
            "{host:?}"
        );
    }
    for (field, value) in [
        ("url", json!("http://dl.acme.example/a")),
        ("sha256", json!("abc")),
        ("sha256", json!("G".repeat(64))),
        ("version", json!("")),
    ] {
        let mut h = full();
        h["tools"][0][field] = value;
        assert!(
            parse(&doc("harness", "content", Some(h))).is_err(),
            "{field}"
        );
    }
    let mut h = full();
    h["tools"][0].as_object_mut().unwrap().remove("sha256");
    assert!(parse(&doc("harness", "content", Some(h))).is_err());
}

#[test]
fn a_parsed_manifest_serialises_back_without_nulls() {
    let m = parse(&doc("harness", "content", Some(full()))).unwrap();
    let out = serde_json::to_value(&m).unwrap();
    assert!(!out.to_string().contains("null"));
    assert_eq!(manifest::parse(&out.to_string()).unwrap(), m);
}

#[test]
fn the_new_refusal_codes_are_stable() {
    assert_eq!(Refusal::HarnessKindTier.code(), "harness_kind_tier");
    assert_eq!(
        Refusal::HarnessSecretLiteral("/x".into()).code(),
        "harness_secret_literal"
    );
    assert_eq!(
        Refusal::HarnessDuplicateId("x".into()).code(),
        "harness_duplicate_id"
    );
    assert_eq!(
        Refusal::HarnessCommandNotAllowed("x".into()).code(),
        "harness_command_not_allowed"
    );
    assert_eq!(Refusal::ContentInvalid(vec![]).code(), "content_invalid");
    assert_eq!(
        Refusal::ContentTooLarge("x".into()).code(),
        "content_too_large"
    );
    assert_eq!(
        Refusal::ContentUnsafePath("x".into()).code(),
        "content_unsafe_path"
    );
    assert_eq!(
        Refusal::ValidatorUnavailable.code(),
        "validator_unavailable"
    );
    let e = parse(&doc("harness", "native", None)).unwrap_err();
    assert_eq!(Refusal::from_manifest_error(&e).code(), "harness_kind_tier");
    let e = parse(&json!({})).unwrap_err();
    assert_eq!(Refusal::from_manifest_error(&e).code(), "manifest_invalid");
}

#[test]
fn a_tool_may_carry_arch_command_and_member() {
    let mut h = full();
    h["tools"][0]["arch"] = json!("arm64");
    h["tools"][0]["command"] = json!("acme-cli");
    h["tools"][0]["member"] = json!("bin/acme-cli");
    let m = parse(&doc("harness", "content", Some(h))).unwrap();
    let t = &m.harness.unwrap().tools[0];
    assert_eq!(t.arch.as_deref(), Some("arm64"));
    assert_eq!(t.command.as_deref(), Some("acme-cli"));
    assert_eq!(t.member.as_deref(), Some("bin/acme-cli"));
    let mut h = full();
    h["tools"][0]["arch"] = json!("amd64");
    assert!(parse(&doc("harness", "content", Some(h))).is_ok());
}

#[test]
fn bad_tool_arch_command_and_member_are_refused() {
    for (field, value) in [
        ("arch", json!("x86")),
        ("arch", json!("")),
        ("command", json!("")),
        ("command", json!("Acme")),
        ("command", json!("a/b")),
        ("command", json!("-acme")),
        ("member", json!("")),
        ("member", json!("/bin/acme")),
        ("member", json!("../acme")),
        ("member", json!("bin/../../acme")),
        ("member", json!("a//b")),
    ] {
        let mut h = full();
        h["tools"][0][field] = value.clone();
        assert!(
            parse(&doc("harness", "content", Some(h))).is_err(),
            "{field} {value}"
        );
    }
}

#[test]
fn enabled_tools_are_checked() {
    let mut h = full();
    h["mcp_servers"][0]["enabled_tools"] = json!(["whoami", "list.x-1_y", "A"]);
    let m = parse(&doc("harness", "content", Some(h))).unwrap();
    assert_eq!(
        m.harness.unwrap().mcp_servers[0].enabled_tools,
        vec!["whoami", "list.x-1_y", "A"]
    );
    for list in [
        json!(["a", "a"]),
        json!([""]),
        json!(["bad name"]),
        json!(["a/b"]),
        json!([1]),
    ] {
        let mut h = full();
        h["mcp_servers"][0]["enabled_tools"] = list.clone();
        assert!(
            parse(&doc("harness", "content", Some(h))).is_err(),
            "{list}"
        );
    }
    let out =
        serde_json::to_value(parse(&doc("harness", "content", Some(full()))).unwrap()).unwrap();
    assert!(!out.to_string().contains("enabled_tools"));
}

#[test]
fn a_tool_id_may_repeat_once_per_arch() {
    let tool = |arch: Option<&str>| {
        let mut t = json!({
            "id": "acme-cli", "url": "https://dl.acme.example/a.tar.gz",
            "sha256": "a".repeat(64), "version": "1"
        });
        if let Some(a) = arch {
            t["arch"] = json!(a);
        }
        t
    };
    let build = |tools: Vec<Value>| {
        let mut h = full();
        h["tools"] = json!(tools);
        parse(&doc("harness", "content", Some(h)))
    };
    assert!(build(vec![tool(Some("arm64")), tool(Some("amd64"))]).is_ok());
    assert!(build(vec![tool(Some("arm64")), tool(Some("arm64"))]).is_err());
    assert!(build(vec![tool(None), tool(None)]).is_err());
    assert!(build(vec![tool(None), tool(Some("arm64"))]).is_err());
}
