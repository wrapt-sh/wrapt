//! D14: the three platform tools over a real database, real identity and the link graph.
//! Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::world::{GrantSpec, World, error_code, ok_content};
use wrapt_core::principal::DataClass;

fn keys(items: &Value) -> Vec<String> {
    items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["other"]["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn whoami_for_a_pat() {
    let w = World::new().await;
    let pat = w.pat(Some(&["tasks:read", "links:read"])).await;
    let (status, body) = w.pat_call(&pat, "wrapt_whoami", json!({})).await;
    assert_eq!(status, 200);
    let me = ok_content(&body);
    assert_eq!(me["user"]["handle"], "@tom");
    assert_eq!(me["user"]["display_name"], "Tom Becker");
    assert_eq!(me["user"]["role"], "member");
    assert_eq!(me["user"]["id"], support::world::TOM.to_string());
    assert_eq!(me["kind"], "pat");
    assert_eq!(me["scopes"], json!(["links:read", "tasks:read"]));
    assert_eq!(me["data_classes"], json!([]), "no dc: scope, no class");
    let toolsets = me["toolsets"].as_array().unwrap();
    assert!(toolsets.contains(&json!("core")) && toolsets.contains(&json!("tasks")));
    assert!(!toolsets.contains(&json!("notes")));
    assert!(!toolsets.contains(&json!("tasks-write")));
    assert_eq!(me["agent"], Value::Null);
    assert_eq!(me["egress"], Value::Null);
    assert_eq!(me["budget"], Value::Null);
}

#[tokio::test]
async fn whoami_for_an_agent() {
    let w = World::new().await;
    let wg1 = w.widget("Fictional widget 1", World::org()).await;
    let who = w
        .grant(
            GrantSpec::new(&["tasks:read", "tasks:write", "links:read"])
                .toolsets(&["core", "tasks", "tasks-write"])
                .classes(&[DataClass::Revenue])
                .limit(World::tasks_limit(&[&wg1]))
                .policies(json!({
                    "tasks:write": {"mode": "direct"},
                    "*": {"mode": "deny"}
                })),
        )
        .await;
    let (status, body) = w.agent_call(&who, "wrapt_whoami", json!({})).await;
    assert_eq!(status, 200);
    let me = ok_content(&body);
    assert_eq!(me["user"]["handle"], "@tom");
    assert_eq!(me["kind"], "agent");
    let scopes = me["scopes"].as_array().unwrap();
    for s in ["tasks:read", "tasks:write", "links:read", "dc:revenue"] {
        assert!(scopes.contains(&json!(s)), "{s} in {scopes:?}");
    }
    assert_eq!(me["data_classes"], json!(["revenue"]));
    assert_eq!(me["toolsets"], json!(["core", "tasks", "tasks-write"]));
    let agent = &me["agent"];
    assert_eq!(agent["on_behalf_of"], support::world::TOM.to_string());
    assert_eq!(agent["subject"], json!({"ref": "TH-1", "kind": "thread"}));
    assert_eq!(agent["grant_id"], who.grant_id.to_string());
    assert_eq!(agent["write_policies"]["tasks:write"]["mode"], "direct");
    assert_eq!(agent["write_policies"]["*"]["mode"], "deny");
    assert_eq!(agent["resource_limit"], json!(["WG-1"]));
    assert_eq!(agent["expires_at"], who.expires_at.to_string());
    assert_eq!(me["egress"], Value::Null);
    assert_eq!(me["budget"], Value::Null);
}

#[tokio::test]
async fn whoami_without_a_limit_has_a_null_limit() {
    let w = World::new().await;
    let who = w.grant(GrantSpec::new(&["tasks:read"])).await;
    let (_, body) = w.agent_call(&who, "wrapt_whoami", json!({})).await;
    assert_eq!(ok_content(&body)["agent"]["resource_limit"], Value::Null);
}

#[tokio::test]
async fn get_maps_every_state_in_input_order() {
    let w = World::new().await;
    let active = w.widget("Fictional widget 1", World::org()).await; // WG-1
    let revenue = w
        .widget("Fictional widget 2", World::class(DataClass::Revenue))
        .await; // WG-2
    let hidden = w
        .widget("Fictional widget 3", World::only(&[support::world::MAYA]))
        .await; // WG-3
    let merged = w.widget("Fictional widget 4", World::org()).await; // WG-4
    w.alias("ENG-9", &merged).await;
    let pat = w.pat(Some(&["tasks:read"])).await;

    let refs = [
        active.key.as_str(),
        revenue.key.as_str(),
        hidden.key.as_str(),
        "WG-999",
        "ENG-9",
        "WG-1#b7f3",
    ];
    let (status, body) = w.pat_call(&pat, "wrapt_get", json!({"refs": refs})).await;
    assert_eq!(status, 200);
    let items = ok_content(&body)["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 6);
    let states: Vec<&str> = items.iter().map(|i| i["state"].as_str().unwrap()).collect();
    assert_eq!(
        states,
        [
            "active",
            "restricted",
            "unavailable",
            "unavailable",
            "active",
            "active"
        ]
    );
    let refs_back: Vec<&str> = items.iter().map(|i| i["ref"].as_str().unwrap()).collect();
    assert_eq!(refs_back, refs);

    assert_eq!(items[0]["title"], "Fictional widget 1");
    assert_eq!(items[0]["canonical_ref"], "WG-1");
    assert_eq!(items[0]["module"], "tasks");
    assert_eq!(items[0]["type"], "widget");
    assert_eq!(items[0]["url"], "/tasks/WG-1");
    assert!(items[0].get("redirected_from").is_none());

    // restricted: exists, no title
    assert_eq!(items[1]["module"], "tasks");
    assert!(items[1].get("title").is_none(), "{}", items[1]);
    assert!(items[1].get("url").is_none());

    // unavailable: nothing at all but the ref and the state, identical for hidden and unknown
    assert_eq!(items[2], json!({"ref": "WG-3", "state": "unavailable"}));
    assert_eq!(items[3], json!({"ref": "WG-999", "state": "unavailable"}));

    // an alias resolves to its target and says where it came from
    assert_eq!(items[4]["canonical_ref"], "WG-4");
    assert_eq!(items[4]["redirected_from"], "ENG-9");
    assert_eq!(items[4]["title"], "Fictional widget 4");

    // an anchor stays on the ref
    assert_eq!(items[5]["ref"], "WG-1#b7f3");
    assert_eq!(items[5]["canonical_ref"], "WG-1");
}

#[tokio::test]
async fn get_fields_project_over_the_chip() {
    let w = World::new().await;
    w.widget("Fictional widget 1", World::org()).await;
    let pat = w.pat(Some(&["tasks:read"])).await;
    let (_, body) = w
        .pat_call(
            &pat,
            "wrapt_get",
            json!({"refs": ["WG-1", "WG-9"], "fields": ["title", "url"]}),
        )
        .await;
    let items = &ok_content(&body)["items"];
    assert_eq!(
        items[0],
        json!({"ref": "WG-1", "state": "active", "title": "Fictional widget 1", "url": "/tasks/WG-1"})
    );
    assert_eq!(items[1], json!({"ref": "WG-9", "state": "unavailable"}));

    let (_, body) = w
        .pat_call(
            &pat,
            "wrapt_get",
            json!({"refs": ["WG-1"], "fields": ["bogus"]}),
        )
        .await;
    assert_eq!(error_code(&body), "validation_failed");
}

#[tokio::test]
async fn get_validates_the_count_and_the_grammar() {
    let w = World::new().await;
    let pat = w.pat(Some(&["tasks:read"])).await;
    for refs in [
        json!([]),
        json!((1..=21).map(|n| format!("WG-{n}")).collect::<Vec<_>>()),
        json!(["not a ref"]),
        json!(["WG-1", "wg-1x!"]),
        json!([""]),
    ] {
        let (status, body) = w.pat_call(&pat, "wrapt_get", json!({"refs": refs})).await;
        assert_eq!(status, 200);
        assert_eq!(error_code(&body), "validation_failed", "{refs}");
    }
    // twenty is fine
    let twenty: Vec<String> = (1..=20).map(|n| format!("WG-{n}")).collect();
    let (_, body) = w.pat_call(&pat, "wrapt_get", json!({"refs": twenty})).await;
    assert_eq!(ok_content(&body)["items"].as_array().unwrap().len(), 20);
}

#[tokio::test]
async fn links_directions_kinds_and_symmetry() {
    let w = World::new().await;
    let hub = w.widget("Fictional hub", World::org()).await; // WG-1
    let out = w.widget("Fictional out", World::org()).await; // WG-2
    let inc = w.widget("Fictional in", World::org()).await; // WG-3
    let sym = w.widget("Fictional sym", World::org()).await; // WG-4
    w.link(&hub, &out, "fx_blocks").await;
    w.link(&inc, &hub, "fx_blocks").await;
    w.link(&hub, &sym, "relates_to").await;
    let pat = w.pat(Some(&["tasks:read", "links:read"])).await;

    let call = |args: Value| {
        let (w, pat) = (&w, &pat);
        async move {
            let (status, body) = w.pat_call(pat, "links_list", args).await;
            assert_eq!(status, 200);
            ok_content(&body).clone()
        }
    };
    let both = call(json!({"ref": "WG-1"})).await;
    let mut got = keys(&both["items"]);
    got.sort();
    assert_eq!(got, ["WG-2", "WG-3", "WG-4"]);
    assert_eq!(both["truncated"], false);
    assert!(both.get("next_cursor").is_none());
    assert_eq!(both["ref"], "WG-1");

    let by_end = |items: &Value, key: &str| {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["other"]["ref"] == key)
            .unwrap()
            .clone()
    };
    let item = by_end(&both["items"], "WG-2");
    assert_eq!(item["kind"], "fx_blocks");
    assert_eq!(item["direction"], "out");
    assert_eq!(item["source"], "user");
    assert!(item["created_at"].as_str().is_some());
    assert_eq!(item["other"]["title"], "Fictional out");
    assert_eq!(item["other"]["module"], "tasks");
    assert_eq!(item["other"]["type"], "widget");
    assert_eq!(item["other"]["state"], "active");
    assert_eq!(by_end(&both["items"], "WG-3")["direction"], "in");
    assert_eq!(by_end(&both["items"], "WG-4")["direction"], "both");

    let outgoing = call(json!({"ref": "WG-1", "direction": "out"})).await;
    let mut got = keys(&outgoing["items"]);
    got.sort();
    assert_eq!(
        got,
        ["WG-2", "WG-4"],
        "a symmetric kind shows in every direction"
    );
    let incoming = call(json!({"ref": "WG-1", "direction": "in"})).await;
    let mut got = keys(&incoming["items"]);
    got.sort();
    assert_eq!(got, ["WG-3", "WG-4"]);

    let by_kind = call(json!({"ref": "WG-1", "kind": "relates_to"})).await;
    assert_eq!(keys(&by_kind["items"]), ["WG-4"]);
    let none = call(json!({"ref": "WG-1", "kind": "attached"})).await;
    assert_eq!(none["items"], json!([]));
}

#[tokio::test]
async fn cursors_round_trip_and_bad_ones_are_rejected() {
    let w = World::new().await;
    let hub = w.widget("Fictional hub", World::org()).await;
    let mut ends = Vec::new();
    for n in 0..5 {
        ends.push(w.widget(&format!("Fictional end {n}"), World::org()).await);
    }
    let pairs: Vec<_> = ends.iter().map(|e| (&hub, e)).collect();
    w.links(&pairs, "fx_blocks").await;
    let pat = w.pat(Some(&["tasks:read", "links:read"])).await;

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut args = json!({"ref": "WG-1", "limit": 2});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let (_, body) = w.pat_call(&pat, "links_list", args).await;
        let page = ok_content(&body);
        pages += 1;
        seen.extend(keys(&page["items"]));
        assert_eq!(
            page["truncated"], false,
            "paging by limit is not truncation"
        );
        match page.get("next_cursor") {
            Some(c) => cursor = Some(c.as_str().unwrap().to_owned()),
            None => break,
        }
        assert!(pages < 10);
    }
    assert_eq!(pages, 3);
    seen.sort();
    let mut want: Vec<String> = ends.iter().map(|e| e.key.clone()).collect();
    want.sort();
    assert_eq!(seen, want, "every link exactly once");

    for bad in ["", "!!!", "e30", "bm90LWpzb24"] {
        let (_, body) = w
            .pat_call(&pat, "links_list", json!({"ref": "WG-1", "cursor": bad}))
            .await;
        assert_eq!(error_code(&body), "validation_failed", "cursor {bad:?}");
    }
}

#[tokio::test]
async fn ends_the_caller_cannot_read_never_appear() {
    let w = World::new().await;
    let hub = w.widget("Fictional hub", World::org()).await; // WG-1
    let visible = w.widget("Fictional visible", World::org()).await; // WG-2
    let hidden = w
        .widget("Fictional hidden", World::only(&[support::world::MAYA]))
        .await; // WG-3
    let revenue = w
        .widget("Fictional revenue", World::class(DataClass::Revenue))
        .await; // WG-4
    let note = w.gadget("Fictional note", World::org()).await; // GD-1
    w.link(&hub, &visible, "fx_blocks").await;
    w.link(&hub, &hidden, "fx_blocks").await;
    w.link(&hub, &revenue, "fx_blocks").await;
    w.link(&hub, &note, "fx_blocks").await;
    let pat = w.pat(Some(&["tasks:read", "links:read"])).await;
    let (_, body) = w.pat_call(&pat, "links_list", json!({"ref": "WG-1"})).await;
    let page = ok_content(&body);
    // the note's module is not in the scopes; the hidden and revenue widgets are not readable
    assert_eq!(keys(&page["items"]), ["WG-2"]);
    assert!(!page.to_string().contains("hidden"));
    assert!(!page.to_string().contains("revenue"));

    // with the module scope the note appears
    let pat = w
        .pat(Some(&["tasks:read", "notes:read", "links:read"]))
        .await;
    let (_, body) = w.pat_call(&pat, "links_list", json!({"ref": "WG-1"})).await;
    let mut got = keys(&ok_content(&body)["items"]);
    got.sort();
    assert_eq!(got, ["GD-1", "WG-2"]);
}

#[tokio::test]
async fn a_target_the_caller_cannot_read_is_not_found() {
    let w = World::new().await;
    w.widget("Fictional hidden", World::only(&[support::world::MAYA]))
        .await; // WG-1
    w.widget("Fictional revenue", World::class(DataClass::Revenue))
        .await; // WG-2
    w.widget("Fictional visible", World::org()).await; // WG-3
    let pat = w.pat(Some(&["tasks:read", "links:read"])).await;
    let mut messages = Vec::new();
    for key in ["WG-1", "WG-2", "WG-999", "GD-1"] {
        let (status, body) = w.pat_call(&pat, "links_list", json!({"ref": key})).await;
        assert_eq!(status, 200);
        assert_eq!(error_code(&body), "not_found", "{key}");
        messages.push(body["result"]["structuredContent"]["message"].clone());
    }
    assert!(
        messages.windows(2).all(|p| p[0] == p[1]),
        "no oracle: {messages:?}"
    );
    let (_, body) = w.pat_call(&pat, "links_list", json!({"ref": "WG-3"})).await;
    assert_eq!(ok_content(&body)["items"], json!([]));
    let (_, body) = w
        .pat_call(&pat, "links_list", json!({"ref": "nonsense"}))
        .await;
    assert_eq!(error_code(&body), "validation_failed");
}

#[tokio::test]
async fn links_list_needs_its_scope() {
    let w = World::new().await;
    let pat = w.pat(Some(&["tasks:read"])).await;
    let (_, body) = w.pat_call(&pat, "links_list", json!({"ref": "WG-1"})).await;
    assert!(
        body.get("error").is_some(),
        "the tool is hidden without links:read: {body}"
    );
}
