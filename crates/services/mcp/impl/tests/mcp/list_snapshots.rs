//! D2: `tools/list` per caller profile, as insta JSON snapshots, plus the listing's invariants.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::tools::*;
use support::*;
use wrapt_core::principal::PolicyMode;
use wrapt_mcp_api::{ToolSpec, Toolset};

fn tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            always_load: true,
            expensive: false,
            run_scoped: false,
            ..read("wrapt.whoami", Toolset::Core, &[])
        },
        ToolSpec {
            always_load: true,
            expensive: false,
            run_scoped: false,
            ..read("links.list", Toolset::Core, &["links:read"])
        },
        fixture_read(),
        fixture_write(),
        comments_list(),
        comments_create(),
        fixture_pii(),
    ]
}

async fn listing(who: wrapt_core::auth::Authenticated) -> Value {
    let gw = gateway(tools(), authenticator(who.clone(), who));
    list_tools(&gw.server.app, PAT_TOKEN).await
}

async fn agent_listing(who: wrapt_core::auth::Authenticated) -> Value {
    let gw = gateway_with(
        tools(),
        wrapt_core::auth::Listener::Sandbox,
        authenticator(who.clone(), who),
        |_| {},
    );
    let mut req = envelope_2026(Some(AGENT_TOKEN), 1, "tools/list", None, json!({}));
    req.headers_mut()
        .insert("x-workplace-sandbox", SANDBOX.parse().unwrap());
    let res = send(&gw.server.app, req).await;
    assert_eq!(res.status().as_u16(), 200);
    let mut v = body_json(res).await;
    v.get_mut("result").unwrap().take()
}

fn names(listing: &Value) -> Vec<&str> {
    listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect()
}

macro_rules! snapshot {
    ($name:literal, $value:expr) => {
        insta::with_settings!({prepend_module_to_snapshot => false, snapshot_path => "snapshots"}, {
            insta::assert_json_snapshot!($name, $value);
        });
    };
}

#[tokio::test]
async fn pat_with_the_cli_preset() {
    let l = listing(cli_pat()).await;
    assert_eq!(
        names(&l),
        [
            "wrapt_whoami",
            "links_list",
            "tasks_fixture_read",
            "tasks_fixture_write",
            "crm_fixture_pii",
            "comments_create",
            "comments_list"
        ]
    );
    snapshot!("pat_cli_preset", l);
}

#[tokio::test]
async fn pat_with_tasks_read_only() {
    let l = listing(pat(&["tasks:read"])).await;
    assert_eq!(names(&l), ["wrapt_whoami", "tasks_fixture_read"]);
    snapshot!("pat_tasks_read", l);
}

#[tokio::test]
async fn agent_with_no_toolsets_sees_core() {
    let l = agent_listing(agent(&[], &["tasks:read", "tasks:write", "links:read"])).await;
    assert_eq!(names(&l), ["wrapt_whoami", "links_list"]);
    snapshot!("agent_no_toolsets", l);
}

#[tokio::test]
async fn agent_with_write_toolset_but_read_scope_does_not_see_write_tools() {
    let l = agent_listing(agent(&["tasks", "tasks-write"], &["tasks:read"])).await;
    assert_eq!(names(&l), ["wrapt_whoami", "tasks_fixture_read"]);
    snapshot!("agent_tasks_read_scope", l);
}

#[tokio::test]
async fn agent_with_a_direct_policy_is_not_review_gated() {
    let who = agent_with(
        &["tasks", "tasks-write"],
        &["tasks:write", "links:read"],
        policies(&[("tasks:write", PolicyMode::Direct)]),
        Default::default(),
    );
    let l = agent_listing(who).await;
    assert_eq!(
        names(&l),
        [
            "wrapt_whoami",
            "links_list",
            "tasks_fixture_read",
            "tasks_fixture_write"
        ]
    );
    let write = &l["tools"][3];
    assert_eq!(write["_meta"]["harness/write"], true);
    assert_eq!(write["_meta"]["harness/review_gated"], false);
    snapshot!("agent_tasks_write_direct", l);
}

#[tokio::test]
async fn agent_with_the_default_policy_is_review_gated() {
    let who = agent(&["tasks", "tasks-write"], &["tasks:write", "links:read"]);
    let l = agent_listing(who).await;
    let write = &l["tools"][3];
    assert_eq!(write["name"], "tasks_fixture_write");
    assert_eq!(write["_meta"]["harness/review_gated"], true);
    snapshot!("agent_tasks_write_default", l);
}

#[tokio::test]
async fn agent_without_links_read_does_not_see_links_list() {
    let l = agent_listing(agent(&["tasks"], &["tasks:read"])).await;
    assert_eq!(names(&l), ["wrapt_whoami", "tasks_fixture_read"]);
    snapshot!("agent_without_links_read", l);
}

#[tokio::test]
async fn a_pat_is_never_review_gated() {
    let l = listing(pat(&["tasks:write"])).await;
    let write = l["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "tasks_fixture_write")
        .unwrap();
    assert_eq!(write["_meta"]["harness/review_gated"], false);
}

#[tokio::test]
async fn every_tool_carries_the_meta_keys_and_annotations() {
    let l = listing(cli_pat()).await;
    for tool in l["tools"].as_array().unwrap() {
        let meta = tool["_meta"].as_object().unwrap();
        for key in [
            "harness/write",
            "harness/review_gated",
            "harness/data_class",
            "harness/returns_untrusted_text",
            "harness/external_channel",
            "anthropic/maxResultSizeChars",
        ] {
            assert!(meta.contains_key(key), "{} lacks {key}", tool["name"]);
        }
        assert_eq!(meta["anthropic/maxResultSizeChars"], 24_000);
        let write = meta["harness/write"] == true;
        assert_eq!(tool["annotations"]["readOnlyHint"], !write);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["annotations"]["openWorldHint"], false);
        assert!(tool["inputSchema"].is_object());
        assert!(tool["outputSchema"].is_object());
        assert!(tool["title"].as_str().is_some_and(|t| !t.is_empty()));
        // alwaysLoad is present only when the tool asks for it
        let always = tool["name"] == "wrapt_whoami"
            || tool["name"] == "links_list"
            || tool["name"] == "tasks_fixture_read";
        assert_eq!(
            meta.contains_key("anthropic/alwaysLoad"),
            always,
            "{}",
            tool["name"]
        );
    }
    let pii = l["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "crm_fixture_pii")
        .unwrap();
    assert_eq!(pii["_meta"]["harness/data_class"], json!(["crm.pii"]));
}

#[tokio::test]
async fn the_listing_is_cacheable_for_thirty_seconds_per_user() {
    let l = listing(cli_pat()).await;
    assert_eq!(l["ttlMs"], 30_000);
    assert_eq!(l["cacheScope"], "private");
}

#[tokio::test]
async fn a_2025_listing_has_the_same_tools() {
    let who = cli_pat();
    let gw = gateway(tools(), authenticator(who.clone(), who));
    let res = send(
        &gw.server.app,
        legacy(Some(PAT_TOKEN), 5, "tools/list", json!({})),
    )
    .await;
    let v = body_json(res).await;
    let l = &v["result"];
    assert_eq!(names(l).len(), 7);
    assert_eq!(l["tools"][0]["name"], "wrapt_whoami");
}

#[tokio::test]
async fn instructions_are_short_and_say_where_to_start() {
    let who = cli_pat();
    let gw = gateway(tools(), authenticator(who.clone(), who));
    let res = send(
        &gw.server.app,
        legacy(Some(PAT_TOKEN), 1, "initialize", initialize_params()),
    )
    .await;
    let v = body_json(res).await;
    let text = v["result"]["instructions"].as_str().unwrap();
    assert!(text.chars().count() <= 4_000, "{}", text.chars().count());
    for needle in ["search", "ref", "untrusted", "harness"] {
        assert!(text.to_lowercase().contains(needle), "{needle}");
    }
    assert!(v["result"]["capabilities"]["tools"].is_object());
}

#[tokio::test]
async fn the_registry_instructions_constant_fits() {
    assert!(wrapt_mcp::instructions::TEXT.chars().count() <= 4_000);
}

#[tokio::test]
async fn pat_cli_profile_with_the_real_platform_tools() {
    let w = support::world::World::with_tools(vec![fixture_read(), fixture_write()]).await;
    let pat = w.pat(None).await;
    let l = w.pat_list(&pat).await;
    assert_eq!(
        names(&l),
        [
            "wrapt_get",
            "wrapt_whoami",
            "links_list",
            "tasks_fixture_read",
            "tasks_fixture_write"
        ]
    );
    // the platform tools are loaded without searching
    for t in l["tools"].as_array().unwrap().iter().take(3) {
        assert_eq!(t["_meta"]["anthropic/alwaysLoad"], true, "{}", t["name"]);
        assert_eq!(t["annotations"]["readOnlyHint"], true);
    }
    snapshot!("pat_cli_platform_tools", l);
}
