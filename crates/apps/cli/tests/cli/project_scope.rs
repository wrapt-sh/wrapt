//! PJ1b T6: the global `--project <slug>` / `WRAPT_PROJECT` scope. It is sent as `?project=` on
//! `wrapt search` and as the `project` argument of MCP tools that declare it; everything else
//! ignores it, and nothing is sent when it is absent.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::tools::ToolServer;

fn tools_list(s: &ToolServer, with_project: &[&str], without: &[&str]) {
    let mut tools = Vec::new();
    for name in with_project {
        tools.push(json!({"name": name,
            "inputSchema": {"type": "object", "properties": {"project": {"type": "string"}}}}));
    }
    for name in without {
        tools.push(json!({"name": name, "inputSchema": {"type": "object", "properties": {}}}));
    }
    s.raw(
        200,
        &serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"result":{"tools":tools}})).unwrap(),
    );
}

fn json_answer(s: &ToolServer, value: &Value) {
    s.raw(200, &serde_json::to_vec(value).unwrap());
}

#[tokio::test]
async fn search_sends_the_project_query_parameter() {
    let s = ToolServer::start().await;
    json_answer(&s, &json!({"groups": []}));
    let out = s
        .run(&["--project", "halcyon", "search", "pilot week"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(
        seen[0].target,
        "/api/v1/search?q=pilot+week&project=halcyon"
    );
}

#[tokio::test]
async fn the_environment_applies_and_the_flag_beats_it() {
    let s = ToolServer::start().await;
    json_answer(&s, &json!({"groups": []}));
    let out = s
        .input_with(&["search", "pilot"], "", &[("WRAPT_PROJECT", "from-env")])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        s.seen()[0].target,
        "/api/v1/search?q=pilot&project=from-env"
    );

    json_answer(&s, &json!({"groups": []}));
    let out = s
        .input_with(
            &["--project", "from-flag", "search", "pilot"],
            "",
            &[("WRAPT_PROJECT", "from-env")],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        s.seen()[1].target,
        "/api/v1/search?q=pilot&project=from-flag"
    );
}

#[tokio::test]
async fn nothing_is_sent_when_no_project_is_given() {
    let s = ToolServer::start().await;
    json_answer(&s, &json!({"groups": []}));
    // An empty variable counts as absent.
    let out = s
        .input_with(&["search", "pilot"], "", &[("WRAPT_PROJECT", "")])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(s.seen()[0].target, "/api/v1/search?q=pilot");

    // A tool call is one request, with no tools/list and no project argument.
    s.result(&json!({"items": []}));
    let out = s.run(&["inbox", "ls"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(s.seen().len(), 2);
    s.assert_call(1, "inbox_list", &json!({}));
}

#[tokio::test]
async fn a_tool_that_declares_project_gets_it() {
    let s = ToolServer::start().await;
    tools_list(&s, &["inbox.list"], &["wrapt.whoami"]);
    s.result(&json!({"items": []}));
    let out = s.run(&["--project", "halcyon", "inbox", "ls"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    assert_eq!(seen[0].body["method"], "tools/list");
    s.assert_call(1, "inbox_list", &json!({"project": "halcyon"}));

    // The listing is read once per run, and a tool without the property gets nothing.
    tools_list(&s, &["inbox.list"], &["wrapt.whoami"]);
    s.result(&json!({"subject": {}}));
    let out = s.run(&["--project", "halcyon", "whoami"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(s.seen().len(), 4);
    s.assert_call(3, "wrapt_whoami", &json!({}));
}

#[tokio::test]
async fn an_explicit_project_argument_is_kept() {
    let s = ToolServer::start().await;
    // No tools/list is needed: the call goes out as written.
    s.result(&json!({"hits": []}));
    let out = s
        .run(&[
            "--project",
            "halcyon",
            "tools",
            "call",
            "search.query",
            "--args",
            r#"{"q":"x","project":"other"}"#,
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(0, "search_query", &json!({"q": "x", "project": "other"}));
}

#[tokio::test]
async fn other_commands_ignore_the_project_and_not_found_exits_4() {
    let s = ToolServer::start().await;
    // `wrapt api` and the Threads `project` command are untouched.
    json_answer(&s, &json!({"ok": true}));
    let out = s
        .run(&["--project", "halcyon", "api", "GET", "/api/v1/health"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(s.seen()[0].target, "/api/v1/health");

    s.raw(
        404,
        br#"{"type":"/problems/not_found","title":"x","status":404,"code":"not_found"}"#,
    );
    let out = s.run(&["--project", "nope", "search", "pilot"]).await;
    assert_eq!(out.code, 4, "{out:?}");
}

#[test]
fn wrapt_project_threads_command_still_parses() {
    use clap::Parser;
    assert!(wrapt_cli::cli::Cli::try_parse_from(["harness", "project", "list"]).is_ok());
    assert!(
        wrapt_cli::cli::Cli::try_parse_from(["harness", "--project", "a", "project", "list"])
            .is_ok()
    );
}
