//! The V1 item kinds through the agent service (plan BD7a, G3): every kind is created and read
//! back, the `type` and `tag` filters and the Markdown outline know the new kinds, patches are
//! validated on the merged item, and the largest accepted items survive create and read.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_boards_api::{
    AgentBatch, AgentUpdate, AgentWriteOptions, BoardsAgent, BoardsError, ItemsPage, ReadFormat,
    ReadItems,
};

use crate::agent_actor::World;

const MAYA: u128 = 2;

fn svc(w: &World) -> Arc<dyn BoardsAgent> {
    wrapt_boards::boards_agent(w.fx.deps.clone())
}

fn batch(v: Value) -> AgentBatch {
    serde_json::from_value(v).unwrap()
}

fn none() -> AgentWriteOptions {
    AgentWriteOptions::default()
}

async fn read(w: &World, key: &str, q: Value) -> ItemsPage {
    svc(w)
        .read_items(
            &w.fx.agent_cx(MAYA),
            key,
            serde_json::from_value(q).unwrap(),
        )
        .await
        .unwrap()
}

fn invalid_at(error: &BoardsError) -> Vec<String> {
    match error {
        BoardsError::Invalid(fields) => fields.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("not invalid: {other:?}"),
    }
}

fn big_table() -> Value {
    // 20 x 20 cells of 20 characters: 8,000 characters, the most a table holds.
    json!({"cells": vec![vec!["c".repeat(20); 20]; 20], "tags": ["big"]})
}

fn big_stroke() -> Value {
    // 1,000 points of about 7 characters per number.
    let pts: Vec<f64> = (0..2000).map(|n| f64::from(n % 900) + 0.5).collect();
    json!({"pts": pts, "bw": 900.0, "bh": 900.0})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_v1_kind_is_created_with_defaults_and_read_with_the_type_and_tag_filters() {
    let w = World::new().await;
    let key = w.fx.board(MAYA, "Plan").await.key;
    let cx = w.fx.agent_cx(MAYA);
    let done = svc(&w)
        .add_items(
            &cx,
            &key,
            batch(json!({"items": [
                {"t": "stroke", "d": {"pts": [0, 0, 50, 20, 100, 0], "bw": 100, "bh": 20}, "s": {"color": "ink", "width": 4}},
                {"t": "table", "d": {"cells": [["Name", "Owner"], ["Plan", "Maya"], ["Ship", "Noor"]]}, "tags": ["ux", "plan"]},
                {"t": "embed", "d": {"url": "https://docs.example/guide"}, "tags": ["ux"]},
                {"t": "embed", "d": {"url": "https://docs.example/rich", "title": "Rich", "site": "Docs"}},
                {"t": "file", "d": {"file": "0193c5a0-0000-7000-8000-000000000001", "name": "spec.pdf", "size": 2048, "mime": "application/pdf"}},
                {"t": "shape", "s": {"shape": "hexagon", "fill": "light_blue"}, "text": "Decide"},
                {"t": "sticky", "text": "Idea", "tags": ["Plan"]},
            ]})),
            none(),
        )
        .await
        .unwrap();
    assert_eq!(done.added.len(), 7);

    let all = read(&w, &key, json!({})).await;
    assert_eq!(all.items.len(), 7);
    let of = |t: &str| -> Vec<&wrapt_boards_api::BoardItem> {
        all.items
            .iter()
            .map(|v| &v.item)
            .filter(|i| i.t == t)
            .collect()
    };
    let stroke = of("stroke")[0];
    assert_eq!((stroke.w, stroke.h), (100.0, 20.0));
    assert_eq!(stroke.d["bw"], json!(100));
    let table = of("table")[0];
    assert_eq!((table.w, table.h), (220.0, 132.0));
    assert_eq!(table.d["tags"], json!(["ux", "plan"]));
    let embeds = of("embed");
    assert_eq!(embeds.len(), 2);
    assert!(embeds.iter().any(|e| e.h == 74.0) && embeds.iter().any(|e| e.h == 150.0));
    assert_eq!(of("file")[0].d["name"], "spec.pdf");
    assert_eq!(of("shape")[0].s["shape"], "hexagon");

    let by_type = read(&w, &key, json!({"types": ["table", "stroke"]})).await;
    assert_eq!(by_type.items.len(), 2);
    let by_tag = read(&w, &key, json!({"tags": ["UX"]})).await;
    assert_eq!(by_tag.items.len(), 2);
    let any_tag = read(&w, &key, json!({"tags": ["ux", "plan"]})).await;
    assert_eq!(
        any_tag.items.len(),
        3,
        "table, embed and the sticky tagged Plan"
    );
    let both = read(&w, &key, json!({"tags": ["ux"], "types": ["embed"]})).await;
    assert_eq!(both.items.len(), 1);
    // Search reaches cells, urls, names and tags.
    assert_eq!(read(&w, &key, json!({"q": "noor"})).await.items.len(), 1);
    assert_eq!(
        read(&w, &key, json!({"q": "docs.example/guide"}))
            .await
            .items
            .len(),
        1
    );
    assert_eq!(
        read(&w, &key, json!({"q": "spec.pdf"})).await.items.len(),
        1
    );
    assert_eq!(read(&w, &key, json!({"q": "plan"})).await.items.len(), 2);

    // The outline names every kind, and a cursor belongs to its tag filter.
    let md = read(&w, &key, json!({"format": "markdown"}))
        .await
        .markdown
        .unwrap();
    assert!(md.contains("- table `"), "{md}");
    assert!(
        md.contains("3x2: Name | Owner / Plan | Maya / Ship | Noor"),
        "{md}"
    );
    assert!(md.contains("#ux #plan"), "{md}");
    assert!(md.contains("- embed `"), "{md}");
    assert!(md.contains("https://docs.example/rich \"Rich\""), "{md}");
    assert!(
        md.contains("- file `") && md.contains("spec.pdf (application/pdf)"),
        "{md}"
    );
    assert!(md.contains("- stroke `"), "{md}");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_kind_data_is_refused_and_nothing_is_written() {
    let w = World::new().await;
    let key = w.fx.board(MAYA, "Plan").await.key;
    let cx = w.fx.agent_cx(MAYA);
    for (item, pointer) in [
        (
            json!({"t": "embed", "d": {"url": "javascript:alert(1)"}}),
            "/items/0/d/url",
        ),
        (
            json!({"t": "embed", "d": {"url": "file:///etc/passwd"}}),
            "/items/0/d/url",
        ),
        (
            json!({"t": "embed", "d": {"title": "no url"}}),
            "/items/0/d/url",
        ),
        (
            json!({"t": "stroke", "d": {"pts": [1, 2, 3], "bw": 1, "bh": 1}}),
            "/items/0/d/pts",
        ),
        (
            json!({"t": "table", "d": {"cells": [["a", "b"], ["c"]]}}),
            "/items/0/d/cells/1",
        ),
        (json!({"t": "file", "d": {"name": "x"}}), "/items/0/d/file"),
        (
            json!({"t": "sticky", "tags": (0..11).map(|n| n.to_string()).collect::<Vec<_>>()}),
            "/items/0/tags",
        ),
        (json!({"t": "image"}), "/items/0/t"),
    ] {
        let error = svc(&w)
            .add_items(&cx, &key, batch(json!({"items": [item]})), none())
            .await
            .unwrap_err();
        assert!(
            invalid_at(&error).contains(&pointer.to_owned()),
            "{pointer}: {error:?}"
        );
    }
    assert!(read(&w, &key, json!({})).await.items.is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_accepted_table_and_stroke_are_created_and_read_whole() {
    let w = World::new().await;
    let key = w.fx.board(MAYA, "Plan").await.key;
    let cx = w.fx.agent_cx(MAYA);
    svc(&w)
        .add_items(
            &cx,
            &key,
            batch(json!({"items": [
                {"t": "table", "d": big_table()},
                {"t": "stroke", "d": big_stroke(), "s": {"color": "ink", "width": 24}},
            ]})),
            none(),
        )
        .await
        .unwrap();
    // Every page, however it is cut, is within the read limit and nothing is lost.
    let mut seen = Vec::new();
    let mut cursor = None;
    for _ in 0..5 {
        let page = svc(&w)
            .read_items(
                &cx,
                &key,
                ReadItems {
                    cursor: cursor.clone(),
                    ..ReadItems::default()
                },
            )
            .await
            .unwrap();
        let size = serde_json::to_string(&serde_json::to_value(&page).unwrap())
            .unwrap()
            .chars()
            .count();
        assert!(size <= 24_000, "{size}");
        seen.extend(page.items.iter().map(|v| v.item.clone()));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), 2);
    let table = seen.iter().find(|i| i.t == "table").unwrap();
    assert_eq!(table.d["cells"].as_array().unwrap().len(), 20);
    let stroke = seen.iter().find(|i| i.t == "stroke").unwrap();
    assert_eq!(stroke.d["pts"].as_array().unwrap().len(), 2000);
    // The outline and a single-item read work too.
    let md = svc(&w)
        .read_items(
            &cx,
            &key,
            ReadItems {
                format: ReadFormat::Markdown,
                ..ReadItems::default()
            },
        )
        .await
        .unwrap();
    assert!(md.markdown.unwrap().contains("- table `"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_item_over_16000_serialized_characters_is_refused() {
    let w = World::new().await;
    let key = w.fx.board(MAYA, "Plan").await.key;
    let cx = w.fx.agent_cx(MAYA);
    let error = svc(&w)
        .add_items(
            &cx,
            &key,
            batch(
                json!({"items": [{"t": "card", "d": {"title": "t", "body": "b".repeat(16_000)}}]}),
            ),
            none(),
        )
        .await
        .unwrap_err();
    assert!(
        invalid_at(&error).contains(&"/items/0/d".to_owned()),
        "{error:?}"
    );
    // Escaping counts: 8,500 quotes serialize to 17,000 characters.
    let error = svc(&w)
        .add_items(
            &cx,
            &key,
            batch(json!({"items": [{"t": "card", "d": {"body": "\"".repeat(8_500)}}]})),
            none(),
        )
        .await
        .unwrap_err();
    assert!(
        invalid_at(&error).contains(&"/items/0/d".to_owned()),
        "{error:?}"
    );
    // The text counts with `d` and `s` against the page the item must fit.
    let error = svc(&w)
        .add_items(
            &cx,
            &key,
            batch(json!({"items": [{"t": "card", "text": "w".repeat(10_000), "d": {"body": "b".repeat(15_000)}}]})),
            none(),
        )
        .await
        .unwrap_err();
    assert!(
        invalid_at(&error).contains(&"/items/0/d".to_owned()),
        "{error:?}"
    );
    assert!(read(&w, &key, json!({})).await.items.is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_patch_is_validated_on_the_merged_item() {
    let w = World::new().await;
    let key = w.fx.board(MAYA, "Plan").await.key;
    let cx = w.fx.agent_cx(MAYA);
    svc(&w)
        .add_items(
            &cx,
            &key,
            batch(json!({"items": [
                {"t": "embed", "d": {"url": "https://docs.example/a"}},
                {"t": "table", "d": {"cells": [["a", "b"]]}},
            ]})),
            none(),
        )
        .await
        .unwrap();
    let page = read(&w, &key, json!({})).await;
    let embed = page.items.iter().find(|v| v.item.t == "embed").unwrap();
    let table = page.items.iter().find(|v| v.item.t == "table").unwrap();
    let update = |v: Value| -> AgentUpdate { serde_json::from_value(v).unwrap() };

    let error = svc(&w)
        .update_items(
            &cx,
            &key,
            update(json!({"patches": [{"id": embed.item.id, "expect": embed.hash, "d": {"url": "javascript:alert(1)"}}]})),
            none(),
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_at(&error), ["/patches/0/d/url"]);
    let error = svc(&w)
        .update_items(
            &cx,
            &key,
            update(json!({"patches": [{"id": table.item.id, "expect": table.hash, "d": {"cells": [["a"], ["b", "c"]]}}]})),
            none(),
        )
        .await
        .unwrap_err();
    assert_eq!(invalid_at(&error), ["/patches/0/d/cells/1"]);
    let error = svc(&w)
        .update_items(
            &cx,
            &key,
            update(json!({"patches": [{"id": table.item.id, "expect": table.hash, "tags": ["x".repeat(25)]}]})),
            none(),
        )
        .await
        .unwrap_err();
    assert!(!invalid_at(&error).is_empty());

    // A valid patch changes the item: new cells, new tags, a moved embed.
    svc(&w)
        .update_items(
            &cx,
            &key,
            update(json!({"patches": [
                {"id": table.item.id, "expect": table.hash, "d": {"cells": [["a", "b"], ["c", "d"]]}, "tags": ["done"]},
                {"id": embed.item.id, "expect": embed.hash, "d": {"title": "Guide"}},
            ]})),
            none(),
        )
        .await
        .unwrap();
    let after = read(&w, &key, json!({"tags": ["done"]})).await;
    assert_eq!(after.items.len(), 1);
    assert_eq!(
        after.items[0].item.d["cells"],
        json!([["a", "b"], ["c", "d"]])
    );
    w.stop().await;
}
