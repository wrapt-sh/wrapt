//! Boards commands use the tool schemas; export pages through every item.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::json;
use support::tools::{ToolServer, assert_uuid_v7};
use wrapt_cli::cli::Cli;

#[test]
fn boards_parsing_aliases_and_exclusive_inputs() {
    for group in ["boards", "board"] {
        for args in [
            vec![group, "list"],
            vec![group, "list", "--filter", "mine", "--sort", "edited"],
            vec![group, "get", "B-3"],
            vec![group, "items", "B-3", "--type", "sticky,card", "--outline"],
            vec![
                group,
                "items",
                "B-3",
                "--type",
                "stroke,table,embed,file",
                "--tag",
                "a,b",
            ],
            vec![group, "find", "retro"],
            vec![group, "create", "--title", "Fictional"],
            vec![group, "create", "--json", "-"],
            vec![group, "add", "B-3", "--items", "items.json"],
            vec![group, "update", "B-3", "--patches", "-"],
            vec![group, "revert", "B-3", "--token", "edit-1"],
            vec![
                group, "arrange", "B-3", "--items", "-", "--layout", "grid", "--cols", "3",
                "--gap", "8",
            ],
            vec![group, "arrange", "B-3", "--items", "-", "--layout", "row"],
            vec![
                group,
                "place",
                "B-3",
                "--item",
                "a",
                "--expect",
                "0123456789ab",
                "--near",
                "b",
                "--side",
                "below",
            ],
            vec![
                group,
                "fit-frame",
                "B-3",
                "--frame",
                "f",
                "--expect",
                "0123456789ab",
                "--children",
                "-",
            ],
            vec![group, "export", "B-3"],
            vec![group, "export", "B-3", "--format", "markdown"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_ok(),
                "{args:?}"
            );
        }
    }
    for args in [
        vec!["boards", "get"],
        vec!["boards", "find"],
        vec!["boards", "add", "B-3"],
        vec!["boards", "update", "B-3"],
        vec!["boards", "revert", "B-3"],
        vec!["boards", "arrange", "B-3", "--items", "-"],
        vec![
            "boards", "arrange", "B-3", "--items", "-", "--layout", "grid",
        ],
        vec![
            "boards", "arrange", "B-3", "--items", "-", "--layout", "ring",
        ],
        vec![
            "boards", "place", "B-3", "--item", "a", "--near", "b", "--side", "right",
        ],
        vec![
            "boards",
            "place",
            "B-3",
            "--item",
            "a",
            "--expect",
            "0123456789ab",
            "--near",
            "b",
            "--side",
            "diagonal",
        ],
        vec![
            "boards",
            "fit-frame",
            "B-3",
            "--frame",
            "f",
            "--children",
            "-",
        ],
        vec!["boards", "list", "--filter", "nobody"],
        vec!["boards", "items", "B-3", "--type", "pen"],
        vec!["boards", "export", "B-3", "--format", "html"],
        vec!["boards", "create"],
        vec!["boards", "items", "B-3", "--include", "unknown"],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_err(),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn boards_help_names_the_tools() {
    let s = ToolServer::start().await;
    for (command, tool) in [
        ("list", "boards.list"),
        ("get", "boards.get"),
        ("items", "boards.read_items"),
        ("find", "boards.find"),
        ("create", "boards.create_board"),
        ("add", "boards.add_items"),
        ("update", "boards.update_items"),
        ("revert", "boards.revert_edit"),
        ("arrange", "boards.arrange_items"),
        ("place", "boards.place_item"),
        ("fit-frame", "boards.fit_frame"),
        ("export", "boards.read_items"),
    ] {
        let out = s.run(&["boards", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{command}: {out:?}");
    }
    assert!(s.run(&["--help"]).await.stdout.contains("[alias: board]"));
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn boards_reads_send_arguments() {
    let s = ToolServer::start().await;
    let list = json!({"items":[{"key":"B-3","title":"Fictional retro"}],"next_cursor":"n"});
    s.result(&list.clone());
    let out = s
        .run(&[
            "boards", "list", "--q", "retro", "--filter", "starred", "--sort", "title", "--limit",
            "5", "--cursor", "c1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), list);
    s.assert_call(
        0,
        "boards_list",
        &json!({"q":"retro","filter":"starred","sort":"title","limit":5,"cursor":"c1"}),
    );
    s.result(&list);
    let out = s.run(&["boards", "list", "--format", "table"]).await;
    assert!(out.stdout.contains("B-3") && out.stdout.contains("Fictional retro"));
    s.assert_call(1, "boards_list", &json!({}));

    s.result(&json!({"key":"B-3"}));
    s.run(&["boards", "get", "B-3"]).await;
    s.assert_call(2, "boards_get", &json!({"key":"B-3"}));

    s.result(&json!({"items":[]}));
    let out = s
        .run(&[
            "boards",
            "items",
            "B-3",
            "--id",
            "a",
            "--id",
            "b",
            "--frame",
            "f1",
            "--region",
            "0,10,200,300.5",
            "--type",
            "sticky,card",
            "--q",
            "idea",
            "--include",
            "connectors,comments",
            "--cursor",
            "cc",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        3,
        "boards_read_items",
        &json!({"key":"B-3","ids":["a","b"],"frame":"f1","region":{"x":0.0,"y":10.0,"w":200.0,"h":300.5},"type":["sticky","card"],"q":"idea","include":["connectors","comments"],"cursor":"cc"}),
    );
    s.result(&json!({"markdown":{"text":"- sticky one\n"}}));
    let out = s
        .run(&["boards", "items", "B-3", "--outline", "--format", "table"])
        .await;
    assert_eq!(out.stdout, "- sticky one\n");
    s.assert_call(
        4,
        "boards_read_items",
        &json!({"key":"B-3","format":"markdown"}),
    );
    s.result(&json!({"items":[]}));
    s.run(&["boards", "find", "retro", "--limit", "3", "--cursor", "x"])
        .await;
    s.assert_call(
        5,
        "boards_find",
        &json!({"query":"retro","limit":3,"cursor":"x"}),
    );
}

#[tokio::test]
async fn boards_writes_send_batches_and_metadata() {
    let s = ToolServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("items.json");
    let items = json!([{"id":"tmp:a","t":"sticky","x":0,"y":0,"text":"Idea"}]);
    std::fs::write(&file, items.to_string()).unwrap();
    let result = json!({"status":"applied","ref":"B-3","revert_token":"e1"});
    s.result(&result.clone());
    let out = s
        .run(&[
            "boards",
            "add",
            "B-3",
            "--items",
            file.to_str().unwrap(),
            "--idempotency-key",
            "k1",
            "--reason",
            "Fictional reason",
            "--confidence",
            "0.8",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "boards_add_items",
        &json!({"key":"B-3","items":items,"idempotency_key":"k1","reason":"Fictional reason","confidence":0.8}),
    );
    // An object with items and layout passes through.
    let both = json!({"items":items,"layout":{"near":"f1"}});
    s.result(&result);
    let out = s
        .input(&["boards", "add", "B-3", "--items", "-"], &both.to_string())
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let mut args = s.seen()[1].body["params"]["arguments"].clone();
    assert_uuid_v7(&args["idempotency_key"]);
    args.as_object_mut().unwrap().remove("idempotency_key");
    assert_eq!(
        args,
        json!({"key":"B-3","items":items,"layout":{"near":"f1"}})
    );

    let patches = json!([{"id":"i1","expect":"0123456789ab","text":"New"}]);
    s.result(&result);
    let out = s
        .input(
            &[
                "boards",
                "update",
                "B-3",
                "--patches",
                "-",
                "--idempotency-key",
                "k2",
            ],
            &patches.to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        2,
        "boards_update_items",
        &json!({"key":"B-3","patches":patches,"idempotency_key":"k2"}),
    );
    s.result(&result);
    let out = s
        .run(&[
            "boards",
            "revert",
            "B-3",
            "--token",
            "e1",
            "--idempotency-key",
            "k3",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        3,
        "boards_revert_edit",
        &json!({"key":"B-3","revert_token":"e1","idempotency_key":"k3"}),
    );
}

#[tokio::test]
async fn boards_layout_helpers_send_the_tool_arguments() {
    let s = ToolServer::start().await;
    let result = json!({"status":"applied","ref":"B-3","revert_token":"e1","skipped":["i3"]});
    let refs = json!([{"id":"i1","expect":"0123456789ab"},{"id":"i2","expect":"ba9876543210"}]);
    s.result(&result.clone());
    let out = s
        .input(
            &[
                "boards",
                "arrange",
                "B-3",
                "--items",
                "-",
                "--layout",
                "grid",
                "--cols",
                "3",
                "--gap",
                "8",
                "--idempotency-key",
                "a1",
                "--reason",
                "Fictional tidy",
            ],
            &refs.to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "boards_arrange_items",
        &json!({"key":"B-3","items":refs,"layout":{"grid":{"cols":3,"gap":8.0}},
            "idempotency_key":"a1","reason":"Fictional tidy"}),
    );
    // A column without a gap leaves the default to the server.
    s.result(&result);
    let out = s
        .input(
            &[
                "boards",
                "arrange",
                "B-3",
                "--items",
                "-",
                "--layout",
                "column",
                "--idempotency-key",
                "a2",
            ],
            &json!({"items": refs}).to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "boards_arrange_items",
        &json!({"key":"B-3","items":refs,"layout":{"column":{}},"idempotency_key":"a2"}),
    );
    s.result(&result);
    let out = s
        .run(&[
            "boards",
            "place",
            "B-3",
            "--item",
            "i1",
            "--expect",
            "0123456789ab",
            "--near",
            "i2",
            "--side",
            "right",
            "--gap",
            "12",
            "--idempotency-key",
            "p1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        2,
        "boards_place_item",
        &json!({"key":"B-3","item":{"id":"i1","expect":"0123456789ab"},"near":"i2",
            "side":"right","gap":12.0,"idempotency_key":"p1"}),
    );
    s.result(&result);
    let out = s
        .input(
            &[
                "boards",
                "fit-frame",
                "B-3",
                "--frame",
                "f1",
                "--expect",
                "0123456789ab",
                "--children",
                "-",
                "--padding",
                "30",
                "--idempotency-key",
                "f1k",
            ],
            &refs.to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        3,
        "boards_fit_frame",
        &json!({"key":"B-3","frame":{"id":"f1","expect":"0123456789ab"},"children":refs,
            "padding":30.0,"idempotency_key":"f1k"}),
    );
}

#[tokio::test]
async fn boards_create_merges_flags_over_json() {
    let s = ToolServer::start().await;
    s.result(&json!({"status":"applied","ref":"B-9"}));
    let out = s
        .input(
            &[
                "boards",
                "create",
                "--json",
                "-",
                "--title",
                "Flag",
                "--idempotency-key",
                "ck",
            ],
            r#"{"title":"Json","description":"D","template":"retro","idempotency_key":"jk"}"#,
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "boards_create_board",
        &json!({"title":"Flag","description":"D","template":"retro","idempotency_key":"ck"}),
    );
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("i.json");
    std::fs::write(&file, r#"[{"t":"text","x":1,"y":2,"text":"Hi"}]"#).unwrap();
    s.result(&json!({"status":"applied","ref":"B-10"}));
    let out = s
        .run(&[
            "boards",
            "create",
            "--title",
            "T",
            "--items",
            file.to_str().unwrap(),
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let args = &s.seen()[1].body["params"]["arguments"];
    assert_eq!(
        args["items"],
        json!({"items":[{"t":"text","x":1,"y":2,"text":"Hi"}]})
    );
    assert_uuid_v7(&args["idempotency_key"]);
}

#[tokio::test]
async fn boards_export_pages_through_every_item() {
    let s = ToolServer::start().await;
    s.result(&json!({"items":[{"id":"i1","t":"sticky","x":1,"y":2,"w":10,"h":10,"hash":"0123456789ab"}],"continue":"p2","doc_seq":4}));
    s.result(&json!({"items":[{"id":"i2","t":"text","x":3,"y":4,"w":10,"h":10,"hash":"ba9876543210"}],"doc_seq":4}));
    let out = s.run(&["boards", "export", "B-3"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.json(),
        json!({"format":"harness-board","version":1,"items":[
            {"id":"i1","t":"sticky","x":1,"y":2,"w":10,"h":10},
            {"id":"i2","t":"text","x":3,"y":4,"w":10,"h":10}]})
    );
    s.assert_call(
        0,
        "boards_read_items",
        &json!({"key":"B-3","format":"json"}),
    );
    s.assert_call(
        1,
        "boards_read_items",
        &json!({"key":"B-3","format":"json","cursor":"p2"}),
    );
}

#[tokio::test]
async fn boards_export_markdown_concatenates_pages() {
    let s = ToolServer::start().await;
    s.result(&json!({"markdown":{"text":"# One\n"},"continue":"p2"}));
    s.result(&json!({"markdown":{"text":"# Two\n"}}));
    let out = s
        .run(&["boards", "export", "B-3", "--format", "markdown"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "# One\n# Two\n");
    s.assert_call(
        1,
        "boards_read_items",
        &json!({"key":"B-3","format":"markdown","cursor":"p2"}),
    );
}

#[tokio::test]
async fn boards_errors_and_bad_input_use_the_exit_table() {
    let s = ToolServer::start().await;
    for (code, exit) in [("not_found", 4), ("forbidden", 5), ("conflict", 6)] {
        let error = s.error(code);
        let out = s
            .input(&["boards", "update", "B-3", "--patches", "-"], "[]")
            .await;
        assert_eq!(out.code, exit, "{out:?}");
        assert_eq!(out.error(), error);
    }
    let n = s.seen().len();
    for (args, input) in [
        (vec!["boards", "add", "B-3", "--items", "-"], "{}"),
        (vec!["boards", "add", "B-3", "--items", "-"], "bad"),
        (vec!["boards", "update", "B-3", "--patches", "-"], "{}"),
        (vec!["boards", "create", "--json", "-"], "[]"),
    ] {
        let out = s.input(&args, input).await;
        assert_eq!(out.code, 2, "{args:?} {out:?}");
        assert_eq!(out.error()["code"], "malformed_request");
    }
    assert_eq!(s.seen().len(), n);
    let out = s
        .run(&["boards", "items", "B-3", "--region", "1,2,3"])
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), n);
}

#[tokio::test]
async fn boards_items_send_the_tag_filter_and_the_v1_types() {
    let s = ToolServer::start().await;
    s.result(&json!({"items":[]}));
    let out = s
        .run(&[
            "boards",
            "items",
            "B-3",
            "--type",
            "stroke,table,embed,file",
            "--tag",
            "ux,research",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "boards_read_items",
        &json!({"key":"B-3","type":["stroke","table","embed","file"],"tag":["ux","research"]}),
    );
}

#[tokio::test]
async fn boards_export_keeps_the_largest_items_whole() {
    // The largest accepted table (20 x 20 cells, 8,000 characters) and stroke (1,000 points).
    let cells: Vec<Vec<String>> = vec![vec!["c".repeat(20); 20]; 20];
    let pts: Vec<f64> = (0..2000).map(|n| f64::from(n % 900) + 0.5).collect();
    let table = json!({"id":"t1","t":"table","x":0,"y":0,"w":2200,"h":880,"d":{"cells":cells,"tags":["big"]},"hash":"0123456789ab"});
    let stroke = json!({"id":"s1","t":"stroke","x":0,"y":0,"w":900,"h":900,"d":{"pts":pts,"bw":900,"bh":900},"s":{"color":"ink","width":3},"hash":"ba9876543210"});
    let s = ToolServer::start().await;
    s.result(&json!({"items":[table.clone()],"continue":"p2","doc_seq":4}));
    s.result(&json!({"items":[stroke.clone()],"doc_seq":4}));
    let out = s.run(&["boards", "export", "B-3"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let exported = out.json();
    let items = exported["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["d"], table["d"]);
    assert_eq!(items[1]["d"], stroke["d"]);
    assert_eq!(items[1]["s"], stroke["s"]);
}
