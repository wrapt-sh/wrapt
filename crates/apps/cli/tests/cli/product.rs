//! Product analytics commands: parsing, wire arguments and output of the five product tools.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::json;
use support::tools::ToolServer;
use wrapt_cli::cli::Cli;

#[test]
fn product_parsing_and_required_arguments() {
    for args in [
        vec!["product", "query", "q.json"],
        vec!["product", "query", "-"],
        vec!["product", "funnel", "f.json"],
        vec!["product", "retention", "r.json"],
        vec!["product", "describe", "--kind", "events"],
        vec![
            "product",
            "describe",
            "--kind",
            "schema",
            "--namespace",
            "app",
        ],
        vec!["product", "metric", "list"],
        vec![
            "product", "metric", "list", "--status", "draft", "--source", "web", "--limit", "5",
        ],
        vec!["product", "metric", "get", "MET-7"],
        vec!["product", "metric", "query", "MET-7", "--range", "90d"],
        vec![
            "product",
            "metric",
            "query",
            "MET-7",
            "--range",
            "90d",
            "--by",
            "week",
            "--segment",
            "properties.plan",
            "--segment",
            "account.plan",
        ],
        vec![
            "product",
            "metric",
            "query",
            "MET-7",
            "--from",
            "2026-10-01T00:00:00Z",
            "--to",
            "2026-10-08T00:00:00Z",
        ],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_ok(),
            "{args:?}"
        );
    }
    for args in [
        vec!["product"],
        vec!["product", "query"],
        vec!["product", "funnel"],
        vec!["product", "retention"],
        vec!["product", "describe"],
        vec!["product", "describe", "--kind", "nope"],
        vec!["product", "metric"],
        vec!["product", "metric", "get"],
        vec!["product", "metric", "query", "MET-7"],
        vec!["product", "metric", "query", "MET-7", "--range", "soon"],
        vec![
            "product", "metric", "query", "MET-7", "--range", "90d", "--by", "year",
        ],
        vec![
            "product",
            "metric",
            "query",
            "MET-7",
            "--range",
            "90d",
            "--from",
            "2026-10-01T00:00:00Z",
        ],
        vec![
            "product",
            "metric",
            "query",
            "MET-7",
            "--from",
            "2026-10-01T00:00:00Z",
        ],
        vec!["product", "metric", "list", "--limit", "0"],
        vec!["product", "metric", "list", "--limit", "101"],
        vec!["product", "metric", "list", "--status", "gone"],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_err(),
            "{args:?}"
        );
    }
}

#[test]
fn a_range_ending_in_a_multibyte_character_is_a_usage_error() {
    for range in ["7д", "д", "9\u{1F600}", "٣d"] {
        let parsed = Cli::try_parse_from([
            "harness", "product", "metric", "query", "MET-7", "--range", range,
        ]);
        assert!(parsed.is_err(), "{range}");
    }
}

#[tokio::test]
async fn help_names_each_tool() {
    let s = ToolServer::start().await;
    for (command, tool) in [
        (vec!["query"], "product.query"),
        (vec!["funnel"], "product.funnel"),
        (vec!["retention"], "product.retention"),
        (vec!["describe"], "product.describe"),
        (vec!["metric", "list"], "product.describe"),
        (vec!["metric", "get"], "product.describe"),
        (vec!["metric", "query"], "product.query_metric"),
    ] {
        let mut args = vec!["product"];
        args.extend(command);
        args.push("--help");
        let out = s.run(&args).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{out:?}");
    }
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn metric_list_and_get_call_describe() {
    let s = ToolServer::start().await;
    s.result(&json!({"items":[{"key":"MET-7","slug":"signups","namespace":"app","source":"product",
        "name":"Signups","status":"draft","current_version":1,"owner":{"handle":"@ada","name":"Ada Example"}}],
        "next_cursor":null}));
    let out = s
        .run(&[
            "product",
            "metric",
            "list",
            "--q",
            "sign",
            "--namespace",
            "app",
            "--source",
            "product",
            "--status",
            "draft",
            "--tag",
            "growth",
            "--limit",
            "10",
            "--cursor",
            "c1",
            "--format",
            "table",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["KEY", "NAME", "NAMESPACE", "SOURCE", "STATUS", "OWNER"]
    );
    assert!(
        out.stdout.contains("MET-7") && out.stdout.contains("Signups"),
        "{out:?}"
    );
    s.assert_call(
        0,
        "product_describe",
        &json!({"kind":"metrics","q":"sign","namespace":"app","source":"product","status":"draft",
            "tag":"growth","limit":10,"cursor":"c1"}),
    );

    s.result(&json!({"key":"MET-7","name":"Signups","status":"draft","namespace":"app"}));
    let out = s.run(&["product", "metric", "get", "MET-7"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "product_describe",
        &json!({"kind":"metric","key":"MET-7"}),
    );

    s.result(&json!({"events":[{"name":"signup","count":3}]}));
    let out = s
        .run(&[
            "product",
            "describe",
            "--kind",
            "events",
            "--namespace",
            "app",
            "--property",
            "demo-site",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        2,
        "product_describe",
        &json!({"kind":"events","namespace":"app","property":"demo-site"}),
    );
}

#[tokio::test]
async fn metric_query_builds_the_range_grain_and_segments() {
    let s = ToolServer::start().await;
    let result = json!({"series":[{"points":[]}],"metric":{"key":"MET-7"}});
    s.result(&result);
    let out = s
        .run(&[
            "product",
            "metric",
            "query",
            "MET-7",
            "--range",
            "90d",
            "--by",
            "week",
            "--segment",
            "properties.plan",
            "--version",
            "2",
            "--compare",
            "previous-period",
            "--timezone",
            "Europe/Berlin",
            "--explain",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "product_query_metric",
        &json!({"key":"MET-7","range":{"last":"90d"},"grain":"week","segments":["properties.plan"],
            "version":2,"compare":"previous_period","timezone":"Europe/Berlin","explain":true}),
    );
    s.result(&result);
    let out = s
        .run(&[
            "product",
            "metric",
            "query",
            "MET-7",
            "--from",
            "2026-10-01T00:00:00Z",
            "--to",
            "2026-10-08T00:00:00Z",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "product_query_metric",
        &json!({"key":"MET-7","range":{"from":"2026-10-01T00:00:00Z","to":"2026-10-08T00:00:00Z"}}),
    );
}

#[tokio::test]
async fn query_funnel_and_retention_send_the_file_or_stdin_as_arguments() {
    let s = ToolServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let query = json!({"kind":"trend","series":[{"id":"A","event":"signup","measure":{"type":"count"}}],
        "range":{"last":"7d"},"grain":"day"});
    let path = dir.path().join("q.json");
    std::fs::write(&path, query.to_string()).unwrap();
    s.result(&json!({"series":[]}));
    let out = s.run(&["product", "query", path.to_str().unwrap()]).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(0, "product_query", &query);

    let funnel = json!({"steps":[{"event":"signup"},{"event":"activated"}],"window":"7d",
        "unit":"user","order":"ordered","range":{"last":"30d"}});
    s.result(&json!({"funnels":[]}));
    let out = s
        .input(&["product", "funnel", "-"], &funnel.to_string())
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(1, "product_funnel", &funnel);

    let retention = json!({"return":{"event":"login"},"period":"week","periods":8,"mode":"bounded",
        "unit":"user","range":{"last":"90d"}});
    s.result(&json!({"cohorts":[]}));
    let out = s
        .input(&["product", "retention", "-"], &retention.to_string())
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(2, "product_retention", &retention);

    let out = s.input(&["product", "query", "-"], "[1]").await;
    assert_eq!(out.code, 2, "{out:?}");
    let out = s.input(&["product", "query", "-"], "not json").await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), 3);
}
