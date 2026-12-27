//! Tasks parsing, wire arguments, output, version reads and error exits.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::{Value, json};
use support::tools::{ToolServer, assert_uuid_v7};
use wrapt_cli::cli::Cli;
use wrapt_cli::{Env, UnavailableStore};

#[test]
fn tasks_parsing_aliases_and_required_arguments() {
    for group in ["tasks", "task"] {
        for args in [
            vec![group, "search"],
            vec![group, "get", "T-1"],
            vec![group, "create", "--title", "Fictional"],
            vec![group, "update", "T-1", "--status", "done"],
            vec![group, "branch", "T-1"],
            vec![group, "open", "T-1"],
        ] {
            assert!(Cli::try_parse_from(std::iter::once("harness").chain(args)).is_ok());
        }
    }
    for args in [
        vec!["tasks"],
        vec!["tasks", "get"],
        vec!["tasks", "create"],
        vec!["tasks", "update"],
        vec!["tasks", "branch"],
        vec!["tasks", "open"],
        vec!["tasks", "create", "--title", "X", "--mode", "invalid"],
        vec!["tasks", "search", "--limit", "bad"],
    ] {
        assert!(Cli::try_parse_from(std::iter::once("harness").chain(args)).is_err());
    }
}

#[tokio::test]
async fn tasks_help_names_each_tool_and_the_alias() {
    let s = ToolServer::start().await;
    for (command, tool) in [
        ("search", "tasks.search"),
        ("get", "tasks.get"),
        ("create", "tasks.create"),
        ("update", "tasks.update"),
        ("branch", "tasks.branch_name"),
    ] {
        let out = s.run(&["tasks", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{out:?}");
    }
    let out = s.run(&["--help"]).await;
    assert!(out.stdout.contains("[alias: task]"), "{out:?}");
    assert!(s.seen().is_empty());
}

fn task() -> Value {
    json!({"key":"T-205","title":"Fictional launch","status":"todo","priority":"high","type":"task","assignee":{"id":"019aa000-0000-7000-8000-000000000001","name":"Maya Example"},"version":7,"description_md":{"trust":"untrusted","source":"T-205","text":"First line\nSecond line\n"},"description_cursor":"d-next","truncated":true})
}

#[tokio::test]
async fn tasks_search_sends_dsl_and_flags_and_prints_json_and_table() {
    let s = ToolServer::start().await;
    let result = json!({"items":[task()],"next_cursor":"next-page","truncated":true});
    s.result(&result.clone());
    let out = s
        .run(&[
            "task",
            "search",
            "status:todo launch",
            "--view",
            "My work",
            "--text",
            "launch",
            "--include-completed",
            "--limit",
            "3",
            "--cursor",
            "previous",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(0,"tasks_search",&json!({"q":"status:todo launch","view":"My work","text":"launch","include_completed":true,"limit":3,"cursor":"previous"}));
    s.result(&result);
    let out = s.run(&["tasks", "search", "--format", "table"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["KEY", "STATUS", "PRIORITY", "ASSIGNEE", "TITLE"]
    );
    assert!(
        out.stdout.contains("Maya Example")
            && out.stdout.contains("Fictional launch")
            && out.stdout.contains("--cursor next-page"),
        "{out:?}"
    );
    assert!(!out.stdout.contains("019aa000"));
    s.assert_call(1, "tasks_search", &json!({}));
}

#[tokio::test]
async fn tasks_get_prints_the_structured_result_or_fields_and_full_description() {
    let s = ToolServer::start().await;
    s.result(&task());
    let out = s
        .run(&["tasks", "get", "T-205", "--description-cursor", "d-prev"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), task());
    s.assert_call(
        0,
        "tasks_get",
        &json!({"key":"T-205","description_cursor":"d-prev"}),
    );
    s.result(&task());
    let out = s.run(&["tasks", "get", "T-205", "--format", "table"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.stdout.contains("T-205")
            && out.stdout.contains("Maya Example")
            && out.stdout.contains("First line\nSecond line\n"),
        "{out:?}"
    );
    assert!(!out.stdout.contains("\"trust\"") && !out.stdout.contains("019aa000"));
    s.assert_call(1, "tasks_get", &json!({"key":"T-205"}));
}

#[tokio::test]
async fn tasks_create_maps_every_flag_and_reads_description() {
    let s = ToolServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let description = dir.path().join("description.md");
    std::fs::write(&description, "Fictional description\n").unwrap();
    let result = json!({"status":"applied","ref":"T-205","version":1});
    s.result(&result.clone());
    let out = s
        .run(&[
            "tasks",
            "create",
            "--title",
            "Fictional launch",
            "--type",
            "bug",
            "--status",
            "todo",
            "--priority",
            "high",
            "--assignee",
            "019aa000-0000-7000-8000-000000000001",
            "--label",
            "backend",
            "--label",
            "urgent",
            "--parent",
            "T-2",
            "--due",
            "2026-11-01",
            "--description",
            description.to_str().unwrap(),
            "--mode",
            "create",
            "--idempotency-key",
            "task-create",
            "--reason",
            "Fictional reason",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(0,"tasks_create",&json!({"title":"Fictional launch","type":"bug","status":"todo","priority":"high","assignee_id":"019aa000-0000-7000-8000-000000000001","labels":["backend","urgent"],"parent":"T-2","due_date":"2026-11-01","description_md":"Fictional description\n","mode":"create","idempotency_key":"task-create","reason":"Fictional reason"}));
}

#[tokio::test]
async fn tasks_create_stdin_json_merges_flags_and_preserves_full_arguments() {
    let s = ToolServer::start().await;
    s.result(&json!({"status":"recorded"}));
    let out=s.input(&["tasks","create","--json","-","--title","Flag title","--priority","high","--idempotency-key","flag-key","--reason","Flag reason"],r#"{"title":"JSON title","priority":"low","mode":"suggest","custom":{"fixture":true},"idempotency_key":"json-key","reason":"JSON reason"}"#).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(0,"tasks_create",&json!({"title":"Flag title","priority":"high","mode":"suggest","custom":{"fixture":true},"idempotency_key":"flag-key","reason":"Flag reason"}));
    s.result(&json!({"status":"proposed","proposal":"PC-1"}));
    let out = s
        .input(
            &["tasks", "create", "--json", "-"],
            r#"{"title":"JSON only","idempotency_key":"json-only"}"#,
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "tasks_create",
        &json!({"title":"JSON only","idempotency_key":"json-only"}),
    );
}

#[tokio::test]
async fn tasks_write_generates_uuid_v7_and_reads_description_from_stdin() {
    let s = ToolServer::start().await;
    s.result(&json!({"status":"applied","ref":"T-205"}));
    let out = s
        .input(
            &[
                "tasks",
                "create",
                "--title",
                "Fictional",
                "--description",
                "-",
                "--format",
                "table",
            ],
            "Description\nfrom stdin",
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("applied") && out.stdout.contains("T-205"));
    let mut args = s.seen()[0].body["params"]["arguments"].clone();
    assert_uuid_v7(&args["idempotency_key"]);
    args.as_object_mut().unwrap().remove("idempotency_key");
    assert_eq!(
        args,
        json!({"title":"Fictional","description_md":"Description\nfrom stdin"})
    );
}

#[tokio::test]
async fn tasks_update_fetches_current_version_then_sends_the_schema_patch() {
    let s = ToolServer::start().await;
    s.result(&task());
    s.result(&json!({"status":"applied","ref":"T-205","version":8}));
    let out = s
        .run(&[
            "tasks",
            "update",
            "T-205",
            "--title",
            "Changed",
            "--status",
            "in_progress",
            "--priority",
            "urgent",
            "--assignee",
            "019aa000-0000-7000-8000-000000000001",
            "--label",
            "one",
            "--label",
            "two",
            "--due",
            "2026-11-02",
            "--idempotency-key",
            "update-1",
            "--reason",
            "Fictional reason",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.json(),
        json!({"status":"applied","ref":"T-205","version":8})
    );
    s.assert_call(0, "tasks_get", &json!({"key":"T-205"}));
    s.assert_call(1,"tasks_update",&json!({"key":"T-205","expected_version":7,"patch":{"title":"Changed","status":"in_progress","priority":"urgent","assignee_id":"019aa000-0000-7000-8000-000000000001","labels":["one","two"],"due_date":"2026-11-02"},"idempotency_key":"update-1","reason":"Fictional reason"}));
}

#[tokio::test]
async fn tasks_update_explicit_or_json_version_skips_get_and_flags_merge_into_patch() {
    let s = ToolServer::start().await;
    for (extra, version) in [(vec!["--expected-version", "12"], 12), (vec![], 4)] {
        s.result(&json!({"status":"applied","ref":"T-205"}));
        let mut argv = vec![
            "tasks", "update", "T-205", "--json", "-", "--status", "done",
        ];
        argv.extend(extra);
        let out=s.input(&argv,r#"{"key":"T-1","patch":{"status":"todo","custom":{"fixture":true}},"expected_version":4}"#).await;
        assert_eq!(out.code, 0, "{out:?}");
        let mut args = s.seen().last().unwrap().body["params"]["arguments"].clone();
        assert_uuid_v7(&args["idempotency_key"]);
        args.as_object_mut().unwrap().remove("idempotency_key");
        assert_eq!(
            args,
            json!({"key":"T-205","patch":{"status":"done","custom":{"fixture":true}},"expected_version":version})
        );
    }
    assert_eq!(s.seen().len(), 2);
}

#[tokio::test]
async fn tasks_branch_prints_only_the_branch_in_table_mode() {
    let s = ToolServer::start().await;
    let result = json!({"key":"T-205","branch":"t-205-fictional-launch"});
    for format in ["json", "table"] {
        s.result(&result.clone());
        let out = s
            .run(&["tasks", "branch", "T-205", "--format", format])
            .await;
        assert_eq!(out.code, 0, "{out:?}");
        if format == "json" {
            assert_eq!(out.json(), result);
        } else {
            assert_eq!(out.stdout, "t-205-fictional-launch\n");
        }
    }
    s.assert_call(0, "tasks_branch_name", &json!({"key":"T-205"}));
    s.assert_call(1, "tasks_branch_name", &json!({"key":"T-205"}));
}

#[tokio::test]
async fn tasks_open_without_a_tty_only_prints_the_url() {
    struct NeverOpen;
    impl wrapt_cli::Browser for NeverOpen {
        fn open(&self, _: &str) -> Result<(), String> {
            panic!("must not open a browser without a TTY")
        }
    }
    let env = Env::empty()
        .with_var("WRAPT_URL", "https://wrapt.example/")
        .with_browser(std::sync::Arc::new(NeverOpen));
    let store = UnavailableStore(wrapt_cli::exit::CliError::failure(
        "must not access the token store",
    ));
    let out = support::run(&["tasks", "open", "T-205"], env, &store).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.stdout, "https://wrapt.example/r/T-205\n");
    assert!(out.stderr.is_empty());
}

#[cfg(unix)]
#[test]
fn tasks_open_with_piped_stdout_never_starts_a_system_opener() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    for name in ["open", "xdg-open"] {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            "#!/bin/sh\nprintf opened > \"$WRAPT_OPENER_MARKER\"\n",
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let marker = dir.path().join("opened");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_wrapt"))
        .args([
            "--server",
            "https://wrapt.example",
            "tasks",
            "open",
            "T-205",
        ])
        .env("PATH", dir.path())
        .env("WRAPT_OPENER_MARKER", &marker)
        .env_remove("WRAPT_FORMAT")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"https://wrapt.example/r/T-205\n");
    assert!(!marker.exists());
}

#[tokio::test]
async fn tasks_tool_errors_use_the_existing_exit_table() {
    let s = ToolServer::start().await;
    for (code, exit) in [
        ("not_found", 4),
        ("forbidden", 5),
        ("conflict", 6),
        ("version_conflict", 6),
        ("precondition_required", 1),
        ("idempotency_key_reused", 6),
    ] {
        let error = s.error(code);
        let out = s
            .run(&[
                "tasks",
                "update",
                "T-205",
                "--status",
                "done",
                "--expected-version",
                "7",
            ])
            .await;
        assert_eq!(out.code, exit, "{out:?}");
        assert!(out.stdout.is_empty());
        assert_eq!(out.error(), error);
    }
    s.error("forbidden");
    let before = s.seen().len();
    let out = s
        .run(&["tasks", "update", "T-205", "--status", "done"])
        .await;
    assert_eq!(out.code, 5, "{out:?}");
    assert_eq!(s.seen().len(), before + 1, "a failed read must not write");
}

#[tokio::test]
async fn tasks_bad_input_fails_before_any_request() {
    let s = ToolServer::start().await;
    for (args, input) in [
        (vec!["tasks", "create", "--json", "-"], "[]"),
        (vec!["tasks", "create", "--json", "-"], "not json"),
        (
            vec!["tasks", "update", "T-1", "--json", "-"],
            r#"{"patch":[]}"#,
        ),
        (
            vec![
                "tasks",
                "create",
                "--title",
                "X",
                "--description",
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
