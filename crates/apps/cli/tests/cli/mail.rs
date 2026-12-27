//! `wrapt mail`: parsing, the tool each command calls, the arguments it sends, the generated
//! idempotency key, the body read from a file or standard input, and the exit codes of failures.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::{Value, json};
use support::tools::{ToolServer, assert_uuid_v7};
use wrapt_cli::cli::Cli;

fn parses(args: &[&str]) -> bool {
    Cli::try_parse_from(std::iter::once("harness").chain(args.iter().copied())).is_ok()
}

fn body_file(text: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
    file
}

fn filed() -> Value {
    json!({"draft": "MD-12", "proposal": "PC-7", "status": "proposed", "note": "held for review"})
}

#[test]
fn mail_parsing_and_required_arguments() {
    for args in [
        vec![
            "mail",
            "draft",
            "--to",
            "ana@acme.example",
            "--subject",
            "Hi",
            "--body-file",
            "f.md",
        ],
        vec![
            "mail",
            "draft",
            "--to",
            "ana@acme.example,bo@acme.example",
            "--cc",
            "cy@acme.example",
            "--subject",
            "Hi",
            "--body-file",
            "-",
            "--source",
            "meeting:M-12",
            "--subject-ref",
            "P-3",
            "--subject-ref",
            "C-4",
            "--on-behalf-of",
            "0192a000-0000-7000-8000-000000000001",
            "--idempotency-key",
            "k",
        ],
        vec![
            "mail",
            "draft",
            "--to",
            "a@x.example",
            "--subject",
            "s",
            "--body-file",
            "-",
            "--source",
            "loop_run:L-3/run-4",
        ],
        vec!["mail", "drafts"],
        vec![
            "mail", "drafts", "--status", "proposed", "--limit", "5", "--cursor", "c",
        ],
        vec!["mail", "drafts", "--status", "pending_submit"],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["mail"],
        vec!["mail", "send"],
        vec!["mail", "draft"],
        vec!["mail", "draft", "--to", "a@x.example", "--subject", "s"],
        vec!["mail", "draft", "--subject", "s", "--body-file", "f"],
        vec!["mail", "draft", "--to", "a@x.example", "--body-file", "f"],
        vec![
            "mail",
            "draft",
            "--to",
            "a@x.example",
            "--subject",
            "s",
            "--body-file",
            "f",
            "--source",
            "meeting",
        ],
        vec![
            "mail",
            "draft",
            "--to",
            "a@x.example",
            "--subject",
            "s",
            "--body-file",
            "f",
            "--source",
            "email:x",
        ],
        vec![
            "mail",
            "draft",
            "--to",
            "a@x.example",
            "--subject",
            "s",
            "--body-file",
            "f",
            "--on-behalf-of",
            "not-a-uuid",
        ],
        vec!["mail", "drafts", "--status", "sending"],
        vec!["mail", "drafts", "--limit", "0"],
        vec!["mail", "drafts", "--limit", "101"],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn help_names_each_tool() {
    let s = ToolServer::start().await;
    for (command, needle) in [
        (vec!["mail", "draft"], "outreach.draft"),
        (vec!["mail", "drafts"], "outreach.drafts"),
    ] {
        let mut args = command.clone();
        args.push("--help");
        let out = s.run(&args).await;
        assert!(
            out.stdout.contains(needle) || out.stderr.contains(needle),
            "{command:?}: {out:?}"
        );
    }
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn draft_calls_the_tool_with_the_body_from_the_file_and_the_given_key() {
    let s = ToolServer::start().await;
    s.result(&filed());
    let file = body_file("Hi **Ana**,\n\na short note.\n");
    let out = s
        .run(&[
            "mail",
            "draft",
            "--to",
            "ana@acme.example,bo@acme.example",
            "--cc",
            "cy@acme.example",
            "--subject",
            "Hello from the example team",
            "--body-file",
            file.path().to_str().unwrap(),
            "--source",
            "meeting:M-12",
            "--subject-ref",
            "P-3",
            "--on-behalf-of",
            "0192a000-0000-7000-8000-000000000001",
            "--idempotency-key",
            "retry-1",
            "--reason",
            "Ana asked for pricing",
            "--format",
            "json",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "outreach_draft",
        &json!({
            "to": ["ana@acme.example", "bo@acme.example"],
            "cc": ["cy@acme.example"],
            "subject": "Hello from the example team",
            "body_md": "Hi **Ana**,\n\na short note.\n",
            "source_ref": {"kind": "meeting", "ref": "M-12"},
            "subject_refs": ["P-3"],
            "on_behalf_of": "0192a000-0000-7000-8000-000000000001",
            "idempotency_key": "retry-1",
            "reason": "Ana asked for pricing"
        }),
    );
    assert_eq!(out.json()["draft"], "MD-12");
    assert_eq!(out.json()["proposal"], "PC-7");
}

#[tokio::test]
async fn a_missing_key_is_generated_and_the_body_can_come_from_stdin() {
    let s = ToolServer::start().await;
    s.result(&filed());
    let out = s
        .input(
            &[
                "mail",
                "draft",
                "--to",
                "ana@acme.example",
                "--subject",
                "Hi",
                "--body-file",
                "-",
            ],
            "From standard input.",
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    let args = &seen[0].body["params"]["arguments"];
    assert_eq!(args["body_md"], "From standard input.");
    assert_uuid_v7(&args["idempotency_key"]);
    // Nothing optional is sent when it was not given.
    for absent in ["cc", "source_ref", "subject_refs", "on_behalf_of", "reason"] {
        assert!(args.get(absent).is_none(), "{absent}");
    }
    // A table answer names the draft, the proposal and the status.
    s.result(&filed());
    let out = s
        .input(
            &[
                "mail",
                "draft",
                "--to",
                "a@x.example",
                "--subject",
                "s",
                "--body-file",
                "-",
                "--format",
                "table",
            ],
            "b",
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("MD-12") && out.stdout.contains("PC-7"),
        "{}",
        out.stdout
    );
}

#[tokio::test]
async fn an_unreadable_body_file_is_a_usage_error_and_nothing_is_called() {
    let s = ToolServer::start().await;
    let out = s
        .run(&[
            "mail",
            "draft",
            "--to",
            "a@x.example",
            "--subject",
            "s",
            "--body-file",
            "/no/such/body.md",
        ])
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn drafts_lists_with_filters() {
    let s = ToolServer::start().await;
    s.result(&json!({"items": [
        {"draft": "MD-12", "status": "proposed", "subject": "Hello", "proposal": "PC-7", "created_at": "2026-11-03T10:00:00Z"}
    ], "next_cursor": null}));
    let out = s
        .run(&[
            "mail", "drafts", "--status", "proposed", "--limit", "5", "--cursor", "c1", "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "outreach_drafts",
        &json!({"status": "proposed", "limit": 5, "cursor": "c1"}),
    );
    assert!(
        out.stdout.contains("MD-12") && out.stdout.contains("Hello"),
        "{}",
        out.stdout
    );
    s.result(&json!({"items": [], "next_cursor": null}));
    let out = s.run(&["mail", "drafts"]).await;
    assert_eq!(out.code, 0);
    s.assert_call(1, "outreach_drafts", &json!({}));
}

#[tokio::test]
async fn failures_map_to_the_exit_codes() {
    for (code, exit) in [
        ("forbidden", 5),
        ("not_found", 4),
        ("conflict", 6),
        ("validation_failed", 2),
        ("service_unavailable", 1),
    ] {
        let s = ToolServer::start().await;
        s.error(code);
        let out = s
            .input(
                &[
                    "mail",
                    "draft",
                    "--to",
                    "a@x.example",
                    "--subject",
                    "s",
                    "--body-file",
                    "-",
                ],
                "b",
            )
            .await;
        assert_eq!(out.code, exit, "{code}: {out:?}");
    }
    // The read tool maps the same way.
    let s = ToolServer::start().await;
    s.error("forbidden");
    assert_eq!(s.run(&["mail", "drafts"]).await.code, 5);
}
