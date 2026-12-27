//! D6 end to end: real agent tokens over the sandbox listener. Scopes, data classes and the
//! resource limit decide what the platform tools and the REST list show. Needs
//! `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::world::{AgentCreds, Entity, GrantSpec, World, ok_content};
use wrapt_core::principal::DataClass;

fn states(body: &Value) -> Vec<String> {
    ok_content(body)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["state"].as_str().unwrap().to_owned())
        .collect()
}

fn ends(body: &Value) -> Vec<String> {
    let mut v: Vec<String> = ok_content(body)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["other"]["ref"].as_str().unwrap().to_owned())
        .collect();
    v.sort();
    v
}

async fn get(w: &World, who: &AgentCreds, refs: &[&str]) -> Value {
    let (status, body) = w.agent_call(who, "wrapt_get", json!({"refs": refs})).await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn links(w: &World, who: &AgentCreds, key: &str) -> Value {
    let (status, body) = w.agent_call(who, "links_list", json!({"ref": key})).await;
    assert_eq!(status, 200, "{body}");
    body
}

#[tokio::test]
async fn an_agent_without_a_module_scope_does_not_see_that_module() {
    let w = World::new().await;
    let hub = w.widget("Fictional hub", World::org()).await; // WG-1
    let other = w.widget("Fictional other", World::org()).await; // WG-2
    let note = w.gadget("Fictional note", World::org()).await; // GD-1
    w.link(&hub, &other, "fx_blocks").await;
    w.link(&hub, &note, "fx_blocks").await;

    let tasks_only = w
        .grant(GrantSpec::new(&["tasks:read", "links:read"]).toolsets(&["core", "tasks"]))
        .await;
    assert_eq!(
        states(&get(&w, &tasks_only, &["WG-1", "GD-1"]).await),
        ["active", "unavailable"]
    );
    assert_eq!(ends(&links(&w, &tasks_only, "WG-1").await), ["WG-2"]);

    let both = w
        .grant(GrantSpec::new(&["tasks:read", "notes:read", "links:read"]))
        .await;
    assert_eq!(
        states(&get(&w, &both, &["WG-1", "GD-1"]).await),
        ["active", "active"]
    );
    assert_eq!(ends(&links(&w, &both, "WG-1").await), ["GD-1", "WG-2"]);
}

#[tokio::test]
async fn a_grant_without_a_class_sees_the_entity_as_restricted() {
    let w = World::new().await;
    let hub = w.widget("Fictional hub", World::org()).await; // WG-1
    let revenue = w
        .widget("Fictional revenue", World::class(DataClass::Revenue))
        .await; // WG-2
    w.link(&hub, &revenue, "fx_blocks").await;

    let without = w.grant(GrantSpec::new(&["tasks:read", "links:read"])).await;
    let body = get(&w, &without, &["WG-2"]).await;
    assert_eq!(states(&body), ["restricted"]);
    assert!(ok_content(&body)["items"][0].get("title").is_none());
    assert!(ends(&links(&w, &without, "WG-1").await).is_empty());

    let with = w
        .grant(GrantSpec::new(&["tasks:read", "links:read"]).classes(&[DataClass::Revenue]))
        .await;
    let body = get(&w, &with, &["WG-2"]).await;
    assert_eq!(states(&body), ["active"]);
    assert_eq!(ends(&links(&w, &with, "WG-1").await), ["WG-2"]);
}

struct Limited {
    wg1: Entity,
    wg2: Entity,
}

async fn limited_world() -> (World, Limited) {
    let w = World::new().await;
    let wg1 = w.widget("Fictional widget 1", World::org()).await; // WG-1
    let wg2 = w.widget("Fictional widget 2", World::org()).await; // WG-2
    let gd1 = w.gadget("Fictional note", World::org()).await; // GD-1
    w.link(&wg1, &wg2, "fx_blocks").await;
    w.link(&wg1, &gd1, "fx_blocks").await;
    w.link(&wg2, &gd1, "fx_blocks").await;
    (w, Limited { wg1, wg2 })
}

#[tokio::test]
async fn a_resource_limit_narrows_its_module_and_leaves_the_others_to_scopes() {
    let (w, l) = limited_world().await;
    let limited = w
        .grant(
            GrantSpec::new(&["tasks:read", "notes:read", "links:read"])
                .limit(World::tasks_limit(&[&l.wg1])),
        )
        .await;
    assert_eq!(
        states(&get(&w, &limited, &["WG-1", "WG-2", "GD-1"]).await),
        ["active", "unavailable", "active"]
    );
    // WG-2 is hidden as a link end and as a target
    assert_eq!(ends(&links(&w, &limited, "WG-1").await), ["GD-1"]);
    let (_, body) = w
        .agent_call(&limited, "links_list", json!({"ref": "WG-2"}))
        .await;
    assert_eq!(body["result"]["structuredContent"]["code"], "not_found");
    // the note's links hide WG-2 too
    assert_eq!(ends(&links(&w, &limited, "GD-1").await), ["WG-1"]);

    // without the notes scope the note follows the scopes, not the limit
    let no_notes = w
        .grant(GrantSpec::new(&["tasks:read", "links:read"]).limit(World::tasks_limit(&[&l.wg1])))
        .await;
    assert_eq!(
        states(&get(&w, &no_notes, &["WG-1", "GD-1"]).await),
        ["active", "unavailable"]
    );
    let _ = l.wg2;
}

#[tokio::test]
async fn the_rest_list_follows_the_limit_and_the_classes() {
    let (w, l) = limited_world().await;
    w.widget("Fictional hidden", World::only(&[support::world::MAYA]))
        .await; // WG-3
    w.widget("Fictional revenue", World::class(DataClass::Revenue))
        .await; // WG-4

    let limited = w
        .grant(GrantSpec::new(&["tasks:read"]).limit(World::tasks_limit(&[&l.wg1])))
        .await;
    let (status, body) = w.agent_rest_tasks(&limited).await;
    assert_eq!(status, 200, "{body}");
    let listed: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap())
        .collect();
    assert_eq!(listed, ["WG-1"]);

    let unlimited = w.grant(GrantSpec::new(&["tasks:read"])).await;
    let (status, body) = w.agent_rest_tasks(&unlimited).await;
    assert_eq!(status, 200, "{body}");
    let mut listed: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap())
        .collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        ["WG-1", "WG-2"],
        "not the hidden one, not the revenue one"
    );

    let with_class = w
        .grant(GrantSpec::new(&["tasks:read"]).classes(&[DataClass::Revenue]))
        .await;
    let (_, body) = w.agent_rest_tasks(&with_class).await;
    assert_eq!(body["items"].as_array().unwrap().len(), 3);

    // no tasks scope at all: nothing
    let none = w.grant(GrantSpec::new(&["notes:read"])).await;
    let (_, body) = w.agent_rest_tasks(&none).await;
    assert_eq!(body["items"], json!([]));
}

#[tokio::test]
async fn the_agent_listing_includes_the_platform_tools() {
    let w = World::new().await;
    let who = w
        .grant(GrantSpec::new(&["tasks:read", "links:read"]).toolsets(&["core", "tasks"]))
        .await;
    let listing = w.agent_list(&who).await;
    let names: Vec<&str> = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["wrapt_get", "wrapt_whoami", "links_list"]);
    insta::with_settings!({prepend_module_to_snapshot => false, snapshot_path => "snapshots"}, {
        insta::assert_json_snapshot!("agent_platform_tools", listing);
    });

    // without links:read the links tool is hidden
    let who = w.grant(GrantSpec::new(&["tasks:read"])).await;
    let listing = w.agent_list(&who).await;
    let names: Vec<&str> = listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["wrapt_get", "wrapt_whoami"]);
}
