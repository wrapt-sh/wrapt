//! Notes commands use the tool schemas, content windows and Markdown export.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::{Value, json};
use support::tools::{ToolServer, assert_uuid_v7};
use wrapt_cli::cli::Cli;

#[test]
fn notes_parsing_aliases_and_exclusive_inputs() {
    for group in ["notes", "note"] {
        for args in [
            vec![group, "search", "roadmap"],
            vec![group, "get", "N-7"],
            vec![
                group,
                "create",
                "--title",
                "Fictional",
                "--space",
                "019aa000-0000-7000-8000-000000000001",
            ],
            vec![group, "create", "--title", "Fictional", "--parent", "N-1"],
            vec![group, "create", "--json", "-"],
            vec![group, "edit", "N-7", "--ops", "ops.json"],
            vec![group, "edit", "N-7", "--append", "-"],
            vec![group, "export", "N-7", "--format", "md"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_ok(),
                "{args:?}"
            );
        }
    }
    for args in [
        vec!["notes", "get"],
        vec!["notes", "search"],
        vec!["notes", "create", "--title", "X"],
        vec!["notes", "create", "--space", "id"],
        vec![
            "notes", "create", "--title", "X", "--space", "id", "--parent", "N-1",
        ],
        vec!["notes", "edit", "N-7"],
        vec!["notes", "edit", "N-7", "--ops", "-", "--append", "-"],
        vec!["notes", "export", "N-7", "--format", "html"],
        vec!["notes", "get", "N-7", "--include", "unknown"],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_err(),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn notes_help_names_tools_and_export_endpoint() {
    let s = ToolServer::start().await;
    for (command, tool) in [
        ("search", "notes.search"),
        ("get", "notes.get"),
        ("create", "notes.create"),
        ("edit", "notes.edit"),
        ("export", "/api/v1/notes/"),
    ] {
        let out = s.run(&["notes", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{out:?}");
    }
    assert!(s.run(&["--help"]).await.stdout.contains("[alias: note]"));
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn notes_search_sends_query_and_paging_and_prints_json_or_table() {
    let s = ToolServer::start().await;
    let result = json!({"items":[{"key":"N-7","title":"Fictional roadmap","anchor":"N-7#plan","kind":"note","snippet":{"trust":"untrusted","source":"N-7","text":"A fictional snippet"}}],"next_cursor":"next","truncated":true});
    s.result(&result.clone());
    let out = s
        .run(&[
            "note", "search", "roadmap", "--limit", "2", "--cursor", "previous",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "notes_search",
        &json!({"query":"roadmap","limit":2,"cursor":"previous"}),
    );
    s.result(&result);
    let out = s
        .run(&["notes", "search", "roadmap", "--format", "table"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["KEY", "TITLE", "ANCHOR", "SNIPPET"]
    );
    assert!(
        out.stdout.contains("N-7#plan")
            && out.stdout.contains("A fictional snippet")
            && out.stdout.contains("--cursor next"),
        "{out:?}"
    );
    assert!(!out.stdout.contains("\"trust\""));
    s.assert_call(1, "notes_search", &json!({"query":"roadmap"}));
}

fn note() -> Value {
    json!({"key":"N-7","title":"Fictional roadmap","version":3,"doc_version":12,"body":{"trust":"untrusted","source":"N-7","text":"# Plan\n\nFirst line\nSecond line\n"},"next_cursor":"next-window","truncated":true})
}

#[tokio::test]
async fn notes_get_sends_window_options_and_prints_window_text_in_table_mode() {
    let s = ToolServer::start().await;
    s.result(&note());
    let out = s
        .run(&[
            "notes",
            "get",
            "N-7",
            "--section",
            "Plan",
            "--cursor",
            "window",
            "--min-version",
            "12",
            "--include",
            "comments,backlinks",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), note());
    s.assert_call(0,"notes_get",&json!({"key":"N-7","section":"Plan","cursor":"window","min_version":12,"include":["comments","backlinks"]}));
    s.result(&note());
    let out = s.run(&["notes", "get", "N-7", "--format", "table"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "# Plan\n\nFirst line\nSecond line\n");
    s.assert_call(1, "notes_get", &json!({"key":"N-7"}));
}

#[tokio::test]
async fn notes_create_sends_schema_names_and_file_markdown() {
    let s = ToolServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let markdown = dir.path().join("page.md");
    std::fs::write(&markdown, "# Fictional page\n").unwrap();
    let result = json!({"status":"applied","ref":"N-7","version":1});
    s.result(&result.clone());
    let out = s
        .run(&[
            "notes",
            "create",
            "--title",
            "Fictional page",
            "--space",
            "019aa000-0000-7000-8000-000000000001",
            "--icon",
            "📄",
            "--markdown",
            markdown.to_str().unwrap(),
            "--attach-to",
            "T-205",
            "--attach-to",
            "N-2",
            "--idempotency-key",
            "note-create",
            "--reason",
            "Fictional reason",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(0,"notes_create",&json!({"title":"Fictional page","space_id":"019aa000-0000-7000-8000-000000000001","icon":"📄","markdown":"# Fictional page\n","attach_to":["T-205","N-2"],"idempotency_key":"note-create","reason":"Fictional reason"}));
    s.result(&json!({"status":"proposed","proposal":"PC-7","review_url":"/review/PC-7"}));
    let out = s
        .input(
            &[
                "notes",
                "create",
                "--title",
                "Child",
                "--parent",
                "N-7",
                "--markdown",
                "-",
                "--format",
                "table",
            ],
            "Child text\n",
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("proposed") && out.stdout.contains("PC-7"));
    let mut args = s.seen()[1].body["params"]["arguments"].clone();
    assert_uuid_v7(&args["idempotency_key"]);
    args.as_object_mut().unwrap().remove("idempotency_key");
    assert_eq!(
        args,
        json!({"title":"Child","parent":"N-7","markdown":"Child text\n"})
    );
}

#[tokio::test]
async fn notes_create_json_from_stdin_or_file_merges_flags_over_arguments() {
    let s = ToolServer::start().await;
    s.result(&json!({"status":"recorded"}));
    let out=s.input(&["notes","create","--json","-","--title","Flag title","--parent","N-7","--attach-to","T-2","--idempotency-key","flag-key","--reason","Flag reason"],r#"{"title":"JSON title","space_id":"019aa000-0000-7000-8000-000000000001","icon":"📄","attach_to":["T-1"],"idempotency_key":"json-key","reason":"JSON reason"}"#).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(0,"notes_create",&json!({"title":"Flag title","parent":"N-7","icon":"📄","attach_to":["T-2"],"idempotency_key":"flag-key","reason":"Flag reason"}));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("args.json");
    let args = json!({"title":"JSON only","parent":"N-7","after":"N-8","markdown":"JSON body","idempotency_key":"json-only"});
    std::fs::write(&file, args.to_string()).unwrap();
    s.result(&json!({"status":"applied","ref":"N-9"}));
    let out = s
        .run(&["notes", "create", "--json", file.to_str().unwrap()])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(1, "notes_create", &args);
}

#[tokio::test]
async fn notes_edit_passes_all_operation_shapes_unchanged() {
    let s = ToolServer::start().await;
    let ops = json!([
        {"op":"str_replace","old":"old","new":"new"},
        {"op":"insert","after_block":"block-1","section":null,"markdown":"Inserted"},
        {"op":"replace_section","heading":"Plan","markdown":"Section"},
        {"op":"append","markdown":"Tail"},
        {"op":"replace_all","markdown":"Whole"}
    ]);
    let result = json!({"status":"proposed","proposal":"PC-7"});
    s.result(&result.clone());
    let out = s
        .input(
            &[
                "notes",
                "edit",
                "N-7",
                "--ops",
                "-",
                "--propose",
                "--base-version",
                "12",
                "--idempotency-key",
                "note-edit",
                "--reason",
                "Fictional reason",
            ],
            &ops.to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(0,"notes_edit",&json!({"key":"N-7","ops":ops,"mode":"propose","base_version":12,"idempotency_key":"note-edit","reason":"Fictional reason"}));
}

#[tokio::test]
async fn notes_edit_reads_ops_file_and_append_file_or_stdin() {
    let s = ToolServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("edit");
    for (flag, content, ops) in [
        (
            "--ops",
            r#"[{"op":"append","markdown":"JSON tail"}]"#,
            json!([{"op":"append","markdown":"JSON tail"}]),
        ),
        (
            "--append",
            "File tail\n",
            json!([{"op":"append","markdown":"File tail\n"}]),
        ),
    ] {
        std::fs::write(&file, content).unwrap();
        s.result(&json!({"status":"applied","ref":"N-7","version":13}));
        let out = s
            .run(&[
                "notes",
                "edit",
                "N-7",
                flag,
                file.to_str().unwrap(),
                "--format",
                "table",
            ])
            .await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains("applied") && out.stdout.contains("N-7"));
        let mut args = s.seen().last().unwrap().body["params"]["arguments"].clone();
        assert_uuid_v7(&args["idempotency_key"]);
        args.as_object_mut().unwrap().remove("idempotency_key");
        assert_eq!(args, json!({"key":"N-7","ops":ops}));
    }
    s.result(&json!({"status":"recorded"}));
    let out = s
        .input(
            &[
                "notes",
                "edit",
                "N-7",
                "--append",
                "-",
                "--idempotency-key",
                "append",
            ],
            "Stdin tail\n",
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(2,"notes_edit",&json!({"key":"N-7","ops":[{"op":"append","markdown":"Stdin tail\n"}],"idempotency_key":"append"}));
}

#[tokio::test]
async fn notes_export_gets_markdown_with_bearer_and_preserves_every_byte() {
    let s = ToolServer::start().await;
    for (args, body) in [
        (
            vec!["notes", "export", "N-7"],
            "---\r\ntitle: Fictional\r\n---\r\n# Plan\n\nTail",
        ),
        (
            vec!["notes", "export", "N-7", "--format", "md"],
            "{\"looks\":\"like JSON\"}\n",
        ),
        (vec!["--format", "json", "notes", "export", "N-7"], ""),
    ] {
        s.raw(200, body.as_bytes());
        let out = s.run(&args).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(out.stdout, body);
        let req = s.seen().last().unwrap().clone();
        assert_eq!(req.method, reqwest::Method::GET);
        assert_eq!(req.target, "/api/v1/notes/N-7/export");
        assert_eq!(req.headers["authorization"], "Bearer hrn_pat_fictional");
        assert_eq!(req.body, Value::Null);
    }
}

#[tokio::test]
async fn notes_tool_and_export_errors_use_the_existing_exit_table() {
    let s = ToolServer::start().await;
    for (code, exit, status) in [
        ("not_found", 4, 404),
        ("forbidden", 5, 403),
        ("conflict", 6, 409),
        ("version_conflict", 6, 409),
        ("precondition_required", 1, 428),
        ("idempotency_key_reused", 6, 422),
    ] {
        let error = s.error(code);
        let out = s
            .input(&["notes", "edit", "N-7", "--append", "-"], "Fictional")
            .await;
        assert_eq!(out.code, exit, "{out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(out.error(), error);
        let problem = json!({"code":code,"status":status,"title":"Fictional refusal"});
        s.raw(status, &serde_json::to_vec(&problem).unwrap());
        let out = s.run(&["notes", "export", "N-7"]).await;
        assert_eq!(out.code, exit, "{out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(out.error(), problem);
    }
}

#[tokio::test]
async fn notes_invalid_files_and_json_fail_before_network() {
    let s = ToolServer::start().await;
    for (args, input) in [
        (vec!["notes", "create", "--json", "-"], "[]"),
        (vec!["notes", "create", "--json", "-"], "bad json"),
        (vec!["notes", "create", "--json", "-"], r#"{"title":"X"}"#),
        (vec!["notes", "edit", "N-7", "--ops", "-"], "{}"),
        (vec!["notes", "edit", "N-7", "--ops", "-"], "bad json"),
        (
            vec![
                "notes",
                "edit",
                "N-7",
                "--append",
                "/no-such-fictional-file",
            ],
            "",
        ),
    ] {
        let out = s.input(&args, input).await;
        assert_eq!(out.code, 2, "{out:?}");
        assert_eq!(out.error()["code"], "malformed_request");
    }
    assert!(s.seen().is_empty());
}
