//! Inbox list parsing, MCP arguments and named table output.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::json;
use support::tools::ToolServer;
use wrapt_cli::cli::Cli;

#[test]
fn inbox_parses_each_tab_and_rejects_unknown_tabs() {
    for tab in [
        "all",
        "needs_action",
        "mentions",
        "review",
        "done",
        "snoozed",
    ] {
        assert!(
            Cli::try_parse_from([
                "harness", "inbox", "ls", "--tab", tab, "--limit", "10", "--cursor", "previous"
            ])
            .is_ok()
        );
    }
    assert!(Cli::try_parse_from(["harness", "inbox", "ls"]).is_ok());
    assert!(Cli::try_parse_from(["harness", "inbox", "ls", "--tab", "unknown"]).is_err());
    assert!(Cli::try_parse_from(["harness", "inbox"]).is_err());
}

#[tokio::test]
async fn inbox_ls_calls_list_and_prints_structured_json_or_named_columns() {
    let s = ToolServer::start().await;
    let result = json!({"items":[{"id":"019aa000-0000-7000-8000-000000000001","class":"review_request","title":"Fictional review","subject":{"ref":"T-205","title":"Fictional launch"},"due_at":"2026-11-01T12:00:00Z","created_at":"2026-10-26T10:00:00Z"}],"next_cursor":"next","truncated":true});
    s.result(&result.clone());
    let out = s
        .run(&[
            "inbox",
            "ls",
            "--tab",
            "needs_action",
            "--limit",
            "5",
            "--cursor",
            "previous",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "inbox_list",
        &json!({"tab":"needs_action","limit":5,"cursor":"previous"}),
    );
    s.result(&result);
    let out = s.run(&["inbox", "ls", "--format", "table"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        [
            "CLASS", "TITLE", "SUBJECT", "SUBJECT", "TITLE", "DUE", "CREATED"
        ]
    );
    for text in [
        "review_request",
        "Fictional review",
        "T-205",
        "Fictional launch",
        "2026-11-01",
        "2026-10-26",
        "--cursor next",
    ] {
        assert!(out.stdout.contains(text), "{out:?}");
    }
    assert!(!out.stdout.contains("019aa000"));
    s.assert_call(1, "inbox_list", &json!({}));
}

#[tokio::test]
async fn inbox_help_names_the_tool_and_failures_keep_the_exit_table() {
    let s = ToolServer::start().await;
    let out = s.run(&["inbox", "ls", "--help"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("inbox.list"), "{out:?}");
    for (code, exit) in [
        ("not_found", 4),
        ("forbidden", 5),
        ("conflict", 6),
        ("version_conflict", 6),
        ("precondition_required", 1),
        ("idempotency_key_reused", 6),
    ] {
        let error = s.error(code);
        let out = s.run(&["inbox", "ls"]).await;
        assert_eq!(out.code, exit, "{out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(out.error(), error);
    }
}
