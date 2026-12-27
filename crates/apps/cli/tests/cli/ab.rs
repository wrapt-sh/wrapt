//! A/B commands: parsing, the tool each one calls, the PRD examples, output and exit codes.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::{Value, json};
use support::tools::{ToolServer, assert_uuid_v7};
use wrapt_cli::cli::Cli;

fn parses(args: &[&str]) -> bool {
    Cli::try_parse_from(std::iter::once("harness").chain(args.iter().copied())).is_ok()
}

#[test]
fn ab_parsing_and_required_arguments() {
    for args in [
        vec!["ab", "search"],
        vec!["ab", "search", "--status", "running", "--json"],
        vec![
            "ab",
            "search",
            "--status",
            "running,stopped",
            "--text",
            "annual",
        ],
        vec!["ab", "get", "AB-14"],
        vec!["ab", "results", "AB-14", "--json"],
        vec!["ab", "plan", "--baseline", "0.0407", "--mde", "0.13"],
        vec!["ab", "flags"],
        vec!["ab", "flags", "pricing-annual-default", "--env", "prod"],
        vec![
            "ab",
            "propose",
            "--origin-task",
            "T-120",
            "--title",
            "Annual first",
        ],
        vec!["ab", "submit", "AB-14", "--expected-version", "3"],
        vec![
            "ab",
            "change",
            "stop",
            "AB-14",
            "--expected-version",
            "3",
            "--stop-reason",
            "srm",
        ],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["ab"],
        vec!["ab", "get"],
        vec!["ab", "results"],
        vec!["ab", "submit"],
        vec!["ab", "change"],
        vec![
            "ab",
            "change",
            "explode",
            "AB-14",
            "--expected-version",
            "3",
        ],
        vec!["ab", "search", "--limit", "0"],
        vec!["ab", "plan", "--baseline", "high"],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn help_names_each_tool() {
    let s = ToolServer::start().await;
    for (command, needle) in [
        (vec!["ab", "search"], "ab.search_experiments"),
        (vec!["ab", "get"], "ab.get_experiment"),
        (vec!["ab", "results"], "ab.get_results"),
        (vec!["ab", "plan"], "ab.plan_sample"),
        (vec!["ab", "flags"], "ab.get_flags"),
        (vec!["ab", "propose"], "ab.propose_experiment"),
        (vec!["ab", "submit"], "ab.submit_review"),
        (vec!["ab", "change"], "ab.propose_change"),
    ] {
        let mut args = command.clone();
        args.push("--help");
        let out = s.run(&args).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(needle), "{command:?}: {out:?}");
    }
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn search_maps_one_status_or_a_list_and_prints_a_table() {
    let s = ToolServer::start().await;
    let rows = json!({"items": [{"key": "AB-14", "title": "Annual plan first", "status": "running",
        "surface": "web", "owner": {"id": "019aa000-0000-7000-8000-000000000001", "name": "Maya Example"}}],
        "next_cursor": "next-page", "truncated": true});
    // The PRD example, verbatim.
    s.result(&rows);
    let out = s.run(&["ab", "search", "--status", "running"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(0, "ab_search_experiments", &json!({"status": ["running"]}));
    s.result(&rows);
    let out = s
        .run(&[
            "ab",
            "search",
            "--status",
            "running,stopped",
            "--text",
            "annual",
            "--view",
            "past",
            "--owner",
            "@me",
            "--surface",
            "web",
            "--property",
            "pricing",
            "--metric",
            "mrr",
            "--decision",
            "ship",
            "--has-alert",
            "--needs-decision",
            "--origin-task",
            "T-120",
            "--limit",
            "5",
            "--cursor",
            "c1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "ab_search_experiments",
        &json!({"status": ["running", "stopped"], "text": "annual", "view": "past",
            "owner": "@me", "surface": "web", "property": "pricing", "metric": "mrr",
            "decision": "ship", "has_alert": true, "needs_decision": true,
            "origin_task": "T-120", "limit": 5, "cursor": "c1"}),
    );
    s.result(&rows);
    let out = s.run(&["ab", "search", "--format", "table"]).await;
    let header: Vec<_> = out
        .stdout
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    assert_eq!(header, ["KEY", "TITLE", "STATUS", "SURFACE", "OWNER"]);
    assert!(out.stdout.contains("Maya Example") && out.stdout.contains("--cursor next-page"));
    assert!(!out.stdout.contains("019aa000"));
    s.assert_call(2, "ab_search_experiments", &json!({}));
    // --json forces JSON whatever the format.
    s.result(&rows);
    let out = s
        .run(&["ab", "search", "--format", "table", "--json"])
        .await;
    assert_eq!(out.json(), rows);
    // A bad status is a usage error before any request.
    let before = s.seen().len();
    let out = s.run(&["ab", "search", "--status", "sleeping"]).await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), before);
}

#[tokio::test]
async fn get_and_results_call_their_tools_and_json_prints_the_document() {
    let s = ToolServer::start().await;
    let doc = json!({"experiment": "AB-14", "snapshots": [], "alerts": [], "truncated": false});
    s.result(&doc);
    let out = s.run(&["ab", "results", "AB-14", "--json"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), doc);
    s.assert_call(0, "ab_get_results", &json!({"experiment": "AB-14"}));
    s.result(&json!({"key": "AB-14", "title": "Annual plan first", "version": 4}));
    let out = s.run(&["ab", "get", "AB-14"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["key"], "AB-14");
    s.assert_call(1, "ab_get_experiment", &json!({"experiment": "AB-14"}));
}

#[tokio::test]
async fn plan_sends_the_prd_example_and_every_option() {
    let s = ToolServer::start().await;
    let plan = json!({"units_per_arm": [23200, 23200], "total_units": 46400,
        "duration_days": null, "weeks": null, "mde_relative": 0.13});
    // The PRD example, verbatim: a conversion by default, no traffic given.
    s.result(&plan);
    let out = s
        .run(&["ab", "plan", "--baseline", "0.0407", "--mde", "0.13"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), plan);
    s.assert_call(
        0,
        "ab_plan_sample",
        &json!({"metric_type": "conversion", "baseline": 0.0407, "mde_rel": 0.13}),
    );
    s.result(&plan);
    let out = s
        .run(&[
            "ab",
            "plan",
            "--baseline",
            "42.5",
            "--variance",
            "900",
            "--units-per-arm",
            "5000",
            "--alpha",
            "0.1",
            "--power",
            "0.9",
            "--weights",
            "0.5,0.25,0.25",
            "--arms",
            "3",
            "--eligible-units-per-day",
            "690",
            "--cuped-correlation",
            "0.4",
            "--audience",
            "eea",
            "--metric-key",
            "mrr",
            "--metric-version",
            "2",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "ab_plan_sample",
        &json!({"metric_type": "mean", "baseline": 42.5, "variance": 900.0, "units_per_arm": 5000,
            "alpha": 0.1, "power": 0.9, "weights": [0.5, 0.25, 0.25], "arms": 3,
            "eligible_units_per_day": 690.0, "cuped_correlation": 0.4, "audience": "eea",
            "metric": {"key": "mrr", "version": 2}}),
    );
    // An explicit type wins.
    s.result(&plan);
    s.run(&[
        "ab",
        "plan",
        "--metric-type",
        "mean",
        "--baseline",
        "3",
        "--variance",
        "2",
        "--mde",
        "0.1",
    ])
    .await;
    assert_eq!(
        s.seen()[2].body["params"]["arguments"]["metric_type"],
        "mean"
    );
}

#[tokio::test]
async fn flags_maps_environment_names() {
    let s = ToolServer::start().await;
    s.result(&json!({"key": "FF-3", "slug": "pricing-annual-default"}));
    // The PRD example, verbatim.
    let out = s
        .run(&["ab", "flags", "pricing-annual-default", "--env", "prod"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "ab_get_flags",
        &json!({"flag": "pricing-annual-default", "environment": "production"}),
    );
    for (given, sent) in [
        ("production", "production"),
        ("staging", "staging"),
        ("stage", "staging"),
        ("dev", "development"),
        ("development", "development"),
        ("qa-eu", "qa-eu"),
    ] {
        s.result(&json!({"key": "FF-3"}));
        s.run(&["ab", "flags", "FF-3", "--env", given]).await;
        let seen = s.seen();
        assert_eq!(
            seen.last().unwrap().body["params"]["arguments"]["environment"],
            sent,
            "{given}"
        );
    }
    s.result(&json!({"items": [], "truncated": false}));
    let out = s
        .run(&[
            "ab", "flags", "--state", "archived", "--text", "pricing", "--limit", "7",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    assert_eq!(
        seen.last().unwrap().body["params"]["arguments"],
        json!({"state": "archived", "text": "pricing", "limit": 7})
    );
}

#[tokio::test]
async fn propose_merges_a_json_file_with_flags_and_generates_a_key() {
    let s = ToolServer::start().await;
    s.result(&json!({"status": "applied", "ref": "AB-20", "version": 1}));
    let out = s
        .input(
            &[
                "ab",
                "propose",
                "--file",
                "-",
                "--title",
                "Flag title",
                "--origin-task",
                "T-120",
                "--confidence",
                "0.7",
                "--reason",
                "From the task",
            ],
            r#"{"title":"File title","hypothesis":"If x then y because z.","unit_type":"user"}"#,
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["ref"], "AB-20");
    let seen = s.seen();
    let args = &seen[0].body["params"]["arguments"];
    assert_eq!(seen[0].body["params"]["name"], "ab_propose_experiment");
    assert_eq!(args["title"], "Flag title");
    assert_eq!(args["hypothesis"], "If x then y because z.");
    assert_eq!(args["unit_type"], "user");
    assert_eq!(args["origin_task"], "T-120");
    assert_eq!(args["confidence"], 0.7);
    assert_eq!(args["reason"], "From the task");
    assert_uuid_v7(&args["idempotency_key"]);

    s.result(&json!({"status": "applied", "ref": "AB-20", "version": 2}));
    let out = s
        .run(&[
            "ab",
            "propose",
            "--experiment",
            "AB-20",
            "--expected-version",
            "1",
            "--hypothesis",
            "If a then b because c.",
            "--idempotency-key",
            "k-1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "ab_propose_experiment",
        &json!({"experiment": "AB-20", "expected_version": 1,
            "hypothesis": "If a then b because c.", "idempotency_key": "k-1"}),
    );
    // A file that is not an object is a usage error.
    let before = s.seen().len();
    let out = s.input(&["ab", "propose", "--file", "-"], "[]").await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), before);
}

#[tokio::test]
async fn submit_sends_the_version_or_reads_it_first() {
    let s = ToolServer::start().await;
    s.result(&json!({"status": "applied", "ref": "AB-14", "version": 4}));
    let out = s
        .run(&[
            "ab",
            "submit",
            "AB-14",
            "--expected-version",
            "3",
            "--idempotency-key",
            "k-2",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "ab_submit_review",
        &json!({"experiment": "AB-14", "expected_version": 3, "idempotency_key": "k-2"}),
    );
    // Without a version, the experiment is read first.
    s.result(&json!({"key": "AB-14", "version": 4}));
    s.result(&json!({"status": "applied", "ref": "AB-14", "version": 5}));
    let out = s
        .run(&["ab", "submit", "AB-14", "--confidence", "0.9"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    assert_eq!(seen[1].body["params"]["name"], "ab_get_experiment");
    let args = &seen[2].body["params"]["arguments"];
    assert_eq!(seen[2].body["params"]["name"], "ab_submit_review");
    assert_eq!(args["expected_version"], 4);
    assert_eq!(args["confidence"], 0.9);
    assert_uuid_v7(&args["idempotency_key"]);
}

#[tokio::test]
async fn change_builds_each_operation() {
    let s = ToolServer::start().await;
    let done = json!({"status": "proposed", "proposal": "PC-9", "review_url": "/review/PC-9"});
    let cases: Vec<(Vec<&str>, Value)> = vec![
        (
            vec!["extend", "AB-14", "--end-at", "2026-11-20T00:00:00Z"],
            json!({"op": "extend", "experiment": "AB-14", "end_at": "2026-11-20T00:00:00Z"}),
        ),
        (
            vec!["replan", "AB-14", "--units-per-arm", "9000"],
            json!({"op": "replan", "experiment": "AB-14", "planned_units_per_arm": 9000}),
        ),
        (
            vec![
                "stop",
                "AB-14",
                "--stop-reason",
                "srm",
                "--text",
                "Mismatch",
            ],
            json!({"op": "stop", "experiment": "AB-14", "stop_reason": "srm", "text": "Mismatch"}),
        ),
        (
            vec![
                "decide",
                "AB-14",
                "--outcome",
                "ship",
                "--variant",
                "B",
                "--early-decision-reason",
                "Clear win",
                "--meeting",
                "M-41",
                "--note",
                "N-7",
            ],
            json!({"op": "decide", "experiment": "AB-14", "outcome": "ship", "variant_key": "B",
                "early_decision_reason": "Clear win", "meeting_ref": "M-41", "note_ref": "N-7"}),
        ),
        (
            vec![
                "flag-state",
                "FF-3",
                "--env",
                "prod",
                "--action",
                "kill",
                "--value",
                "false",
            ],
            json!({"op": "flag_state", "flag": "FF-3", "environment": "production",
                "action": "kill", "value": false}),
        ),
    ];
    for (i, (tail, expected)) in cases.into_iter().enumerate() {
        s.result(&done);
        let mut args = vec!["ab", "change"];
        args.extend(tail);
        args.extend([
            "--expected-version",
            "3",
            "--idempotency-key",
            "k",
            "--reason",
            "Why",
            "--confidence",
            "0.8",
        ]);
        let out = s.run(&args).await;
        assert_eq!(out.code, 0, "{args:?}: {out:?}");
        assert_eq!(out.json()["proposal"], "PC-9");
        let mut want = expected;
        let o = want.as_object_mut().unwrap();
        o.insert("expected_version".into(), json!(3));
        o.insert("idempotency_key".into(), json!("k"));
        o.insert("reason".into(), json!("Why"));
        o.insert("confidence".into(), json!(0.8));
        s.assert_call(i, "ab_propose_change", &want);
    }
    // flag-rules reads the rules from a JSON array.
    s.result(&done);
    let out = s
        .input(
            &[
                "ab",
                "change",
                "flag-rules",
                "FF-3",
                "--env",
                "staging",
                "--rules",
                "-",
                "--expected-version",
                "3",
                "--idempotency-key",
                "k",
            ],
            r#"[{"kind":"force","value":true}]"#,
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    let args = &seen.last().unwrap().body["params"]["arguments"];
    assert_eq!(args["op"], "flag_rules");
    assert_eq!(args["environment"], "staging");
    assert_eq!(args["rules"], json!([{"kind": "force", "value": true}]));
    // A fresh key is generated.
    s.result(&done);
    s.run(&[
        "ab",
        "change",
        "stop",
        "AB-14",
        "--stop-reason",
        "business",
        "--expected-version",
        "3",
    ])
    .await;
    assert_uuid_v7(&s.seen().last().unwrap().body["params"]["arguments"]["idempotency_key"]);
}

#[tokio::test]
async fn tool_failures_use_the_exit_table() {
    let s = ToolServer::start().await;
    for (code, exit) in [("forbidden", 5), ("not_found", 4), ("version_conflict", 6)] {
        s.error(code);
        let out = s.run(&["ab", "results", "AB-99", "--json"]).await;
        assert_eq!(out.code, exit, "{code}: {out:?}");
        assert_eq!(out.error()["code"], code);
        assert!(out.stdout.is_empty());
    }
    s.error("version_conflict");
    let out = s
        .run(&[
            "ab",
            "change",
            "stop",
            "AB-14",
            "--stop-reason",
            "srm",
            "--expected-version",
            "1",
        ])
        .await;
    assert_eq!(out.code, 6, "{out:?}");
}
