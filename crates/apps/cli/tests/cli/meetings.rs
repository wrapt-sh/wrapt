//! Meetings commands: parsing, wire arguments and output of the six read tools.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::json;
use support::tools::ToolServer;
use wrapt_cli::cli::Cli;

#[test]
fn meetings_parsing_aliases_and_required_arguments() {
    for group in ["meetings", "meeting"] {
        for args in [
            vec![group, "search", "pricing"],
            vec![
                group,
                "search",
                "pricing",
                "--from",
                "2026-10-01",
                "--to",
                "2026-10-31",
            ],
            vec![group, "list"],
            vec![group, "list", "--when", "upcoming", "--kind", "external"],
            vec![group, "get", "M-41"],
            vec![group, "get-transcript", "M-41", "--from-ms", "900000"],
            vec![group, "decisions"],
            vec![group, "actions", "--state", "suggested", "--owner", "me"],
            vec![group, "record", "M-41"],
            vec![group, "record", "M-41", "--private", "--reason", "HR"],
            vec![group, "skip", "M-41", "--idempotency-key", "k"],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_ok(),
                "{args:?}"
            );
        }
    }
    for args in [
        vec!["meetings"],
        vec!["meetings", "search"],
        vec!["meetings", "get"],
        vec!["meetings", "get-transcript"],
        vec!["meetings", "search", "x", "--limit", "0"],
        vec!["meetings", "search", "x", "--limit", "101"],
        vec!["meetings", "list", "--kind", "invalid"],
        vec!["meetings", "list", "--when", "someday"],
        vec!["meetings", "actions", "--state", "invalid"],
        vec!["meetings", "get-transcript", "M-1", "--from-ms", "-5"],
        vec!["meetings", "record"],
        vec!["meetings", "skip"],
        vec!["meetings", "skip", "M-1", "--private"],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_err(),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn meetings_help_names_each_tool_and_the_alias() {
    let s = ToolServer::start().await;
    for (command, tool) in [
        ("search", "meetings.search"),
        ("list", "meetings.list"),
        ("get", "meetings.get"),
        ("get-transcript", "meetings.get_transcript"),
        ("decisions", "meetings.list_decisions"),
        ("actions", "meetings.list_action_items"),
        ("record", "meetings.set_recording"),
        ("skip", "meetings.set_recording"),
    ] {
        let out = s.run(&["meetings", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{out:?}");
    }
    assert!(s.run(&["--help"]).await.stdout.contains("[alias: meeting]"));
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn search_sends_filters_and_prints_json_or_a_table_with_the_anchor() {
    let s = ToolServer::start().await;
    let result = json!({"items":[{"ref":"M-41","title":"Fictional growth sync","occurred_at":"2026-10-20T10:00:00Z",
        "snippet":{"trust":"untrusted","source":"M-41","text":"ship the pricing page"},
        "anchor":"M-41@00:02:10","score":2.5}],"next_cursor":"more","truncated":true});
    s.result(&result.clone());
    let out = s
        .run(&[
            "meetings",
            "search",
            "pricing page",
            "--participant",
            "me",
            "--theme",
            "pricing",
            "--topic",
            "launch",
            "--kind",
            "internal",
            "--category",
            "team",
            "--platform",
            "meet",
            "--from",
            "2026-10-01",
            "--to",
            "2026-10-31",
            "--limit",
            "5",
            "--cursor",
            "prev",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "meetings_search",
        &json!({"query":"pricing page","participant":"me","theme":"pricing","topic":"launch",
            "kind":"internal","category":"team","platform":"meet","from":"2026-10-01",
            "to":"2026-10-31","limit":5,"cursor":"prev"}),
    );
    s.result(&result);
    let out = s
        .run(&["meeting", "search", "pricing", "--format", "table"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["KEY", "TITLE", "WHEN", "ANCHOR", "SNIPPET"]
    );
    assert!(
        out.stdout.contains("M-41@00:02:10") && out.stdout.contains("ship the pricing page"),
        "{out:?}"
    );
    s.assert_call(1, "meetings_search", &json!({"query":"pricing"}));
}

#[tokio::test]
async fn list_get_and_the_transcript_send_their_arguments() {
    let s = ToolServer::start().await;
    s.result(&json!({"items":[{"key":"M-41","title":"Fictional sync","started_at":"2026-10-20T10:00:00Z","kind":"internal","category":"team"}],"next_cursor":null,"truncated":false}));
    let out = s
        .run(&[
            "meetings",
            "list",
            "--when",
            "upcoming",
            "--kind",
            "external",
            "--category",
            "unknown",
            "--platform",
            "zoom",
            "--participant",
            "me",
            "--limit",
            "10",
            "--cursor",
            "c1",
            "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("M-41") && out.stdout.contains("Fictional sync"),
        "{out:?}"
    );
    s.assert_call(
        0,
        "meetings_list",
        &json!({"when":"upcoming","kind":"external","category":"unknown","platform":"zoom",
            "participant":"me","limit":10,"cursor":"c1"}),
    );

    s.result(&json!({"key":"M-41","title":"Fictional sync","version":3,"kind":"internal",
        "summary":{"source":"granola","body":{"trust":"untrusted","source":"M-41","text":"The summary text"}},
        "truncated":false}));
    let out = s
        .run(&["meetings", "get", "M-41", "--format", "table"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("The summary text") && out.stdout.contains("M-41"),
        "{out:?}"
    );
    s.assert_call(1, "meetings_get", &json!({"key":"M-41"}));

    s.result(&json!({"key":"M-41","from_ms":900_000,"to_ms":1_799_999,"speakers":[],
        "transcript":{"trust":"untrusted","source":"M-41@00:15:00","text":"[00:15:02 Ben Example] Hello"},
        "next_from_ms":null,"truncated":false}));
    let out = s
        .run(&[
            "meetings",
            "get-transcript",
            "M-41",
            "--from-ms",
            "900000",
            "--speaker",
            "Ben Example",
            "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("[00:15:02 Ben Example] Hello"),
        "{out:?}"
    );
    s.assert_call(
        2,
        "meetings_get_transcript",
        &json!({"key":"M-41","from_ms":900_000,"speaker":"Ben Example"}),
    );
}

#[tokio::test]
async fn decisions_and_actions_send_their_filters_and_print_tables() {
    let s = ToolServer::start().await;
    s.result(&json!({"items":[{"id":"d1","text":{"trust":"untrusted","source":"M-41","text":"Ship it this week"},
        "meeting":"M-41","meeting_title":"Fictional sync","meeting_at":"2026-10-20T10:00:00Z"}],
        "next_cursor":null,"truncated":false}));
    let out = s
        .run(&[
            "meetings",
            "decisions",
            "--meeting",
            "M-41",
            "--from",
            "2026-10-01",
            "--to",
            "2026-10-31",
            "--limit",
            "7",
            "--cursor",
            "c",
            "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("Ship it this week") && out.stdout.contains("M-41"),
        "{out:?}"
    );
    s.assert_call(
        0,
        "meetings_list_decisions",
        &json!({"meeting":"M-41","from":"2026-10-01","to":"2026-10-31","limit":7,"cursor":"c"}),
    );

    s.result(&json!({"items":[{"id":"a1","text":{"trust":"untrusted","source":"M-41","text":"Update the checklist"},
        "owner":"Cleo Example","state":"suggested","task_ref":"T-9","meeting":"M-41"}],
        "next_cursor":null,"truncated":false}));
    let out = s
        .run(&[
            "meetings",
            "actions",
            "--state",
            "suggested",
            "--owner",
            "me",
            "--meeting",
            "M-41",
            "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("Update the checklist")
            && out.stdout.contains("T-9")
            && out.stdout.contains("Cleo Example"),
        "{out:?}"
    );
    s.assert_call(
        1,
        "meetings_list_action_items",
        &json!({"state":"suggested","owner":"me","meeting":"M-41"}),
    );
}

#[tokio::test]
async fn search_and_list_send_company_series_and_language() {
    let s = ToolServer::start().await;
    s.result(&json!({"items":[],"next_cursor":null,"truncated":false}));
    let out = s
        .run(&[
            "meetings",
            "search",
            "pricing",
            "--company",
            "C-12",
            "--series",
            "0192e3a4-5b6c-7d8e-9f01-23456789abcd",
            "--language",
            "en",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "meetings_search",
        &json!({"query":"pricing","company":"C-12",
            "series":"0192e3a4-5b6c-7d8e-9f01-23456789abcd","language":"en"}),
    );
    s.result(&json!({"items":[],"next_cursor":null,"truncated":false}));
    let out = s
        .run(&[
            "meetings",
            "list",
            "--company",
            "C-12",
            "--series",
            "0192e3a4-5b6c-7d8e-9f01-23456789abcd",
            "--language",
            "de",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "meetings_list",
        &json!({"company":"C-12","series":"0192e3a4-5b6c-7d8e-9f01-23456789abcd","language":"de"}),
    );
    // Help names the flags.
    for command in ["search", "list"] {
        let help = s.run(&["meetings", command, "--help"]).await.stdout;
        for flag in ["--company", "--series", "--language"] {
            assert!(help.contains(flag), "{command}: {help}");
        }
    }
}

#[tokio::test]
async fn cli_record_and_skip_over_mcp() {
    let s = ToolServer::start().await;
    s.result(&json!({"status":"applied","target":"M-41","action":"import","before":"skip","after":"import"}));
    let out = s.run(&["meetings", "record", "M-41"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    let args = &seen[0].body["params"]["arguments"];
    assert_eq!(args["target"], "M-41");
    assert_eq!(args["action"], "import");
    support::tools::assert_uuid_v7(&args["idempotency_key"]);
    assert!(args.get("reason").is_none());

    // Private, with a reason and a retry key, on a series.
    let series = "0192b0aa-0000-7000-8000-000000000001";
    s.result(&json!({"status":"applied","target":series,"action":"private","before":"import","after":"private"}));
    let out = s
        .run(&[
            "meetings",
            "record",
            series,
            "--private",
            "--reason",
            "HR topic",
            "--idempotency-key",
            "retry-1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "meetings_set_recording",
        &json!({"target":series,"action":"private","reason":"HR topic","idempotency_key":"retry-1"}),
    );

    // Skip; an agent-made request answers proposed and the review URL is printed.
    s.result(&json!({"status":"proposed","proposal":"PC-12","review_url":"/review/PC-12"}));
    let out = s
        .run(&[
            "meeting",
            "skip",
            "M-41",
            "--idempotency-key",
            "k9",
            "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("PC-12") && out.stdout.contains("/review/PC-12"),
        "{out:?}"
    );
    s.assert_call(
        2,
        "meetings_set_recording",
        &json!({"target":"M-41","action":"skip","idempotency_key":"k9"}),
    );

    // The server's refusal reaches the exit code.
    s.error("forbidden");
    let out = s.run(&["meetings", "skip", "M-41"]).await;
    assert_ne!(out.code, 0, "{out:?}");
}
