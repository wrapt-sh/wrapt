//! Revenue commands: parsing, wire arguments and output of the read tools (DT7c J1, D18).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::json;
use support::tools::ToolServer;
use wrapt_cli::cli::Cli;

#[test]
fn revenue_parsing_and_required_arguments() {
    for args in [
        vec!["revenue", "summary"],
        vec![
            "revenue",
            "summary",
            "--source",
            "toucan",
            "--from",
            "2026-10-01",
            "--to",
            "2026-10-31",
            "--granularity",
            "week",
        ],
        vec!["revenue", "customer", "--source", "toucan", "--id", "cus_1"],
        vec!["revenue", "customer", "--company", "C-12"],
        vec!["revenue", "movements"],
        vec![
            "revenue",
            "movements",
            "--kind",
            "churn",
            "--order",
            "largest",
            "--limit",
            "5",
        ],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_ok(),
            "{args:?}"
        );
    }
    for args in [
        vec!["revenue"],
        vec!["revenue", "customer"],
        vec!["revenue", "customer", "--id", "cus_1"],
        vec!["revenue", "customer", "--company", "C-12", "--id", "cus_1"],
        vec!["revenue", "summary", "--granularity", "decade"],
        vec!["revenue", "movements", "--kind", "gone"],
        vec!["revenue", "movements", "--order", "oldest"],
        vec!["revenue", "movements", "--limit", "0"],
        vec!["revenue", "movements", "--limit", "101"],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_err(),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn help_names_each_tool() {
    let s = ToolServer::start().await;
    for (command, tool) in [
        ("summary", "revenue.get_summary"),
        ("customer", "revenue.get_customer"),
        ("movements", "revenue.list_movements"),
    ] {
        let out = s.run(&["revenue", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{out:?}");
    }
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn the_commands_call_the_revenue_tools_with_their_options() {
    let s = ToolServer::start().await;
    let summary = json!({"source":"toucan","tiles":{"mrr_cents":21000}});
    s.result(&summary);
    let out = s
        .run(&[
            "revenue",
            "summary",
            "--source",
            "toucan",
            "--from",
            "2026-10-01",
            "--to",
            "2026-10-31",
            "--granularity",
            "week",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), summary);
    s.assert_call(
        0,
        "revenue_get_summary",
        &json!({"source":"toucan","from":"2026-10-01","to":"2026-10-31","granularity":"week"}),
    );

    s.result(&json!({"customers":[]}));
    let out = s
        .run(&["revenue", "customer", "--source", "toucan", "--id", "cus_1"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "revenue_get_customer",
        &json!({"source":"toucan","customer_id":"cus_1"}),
    );
    s.result(&json!({"customers":[]}));
    let out = s.run(&["revenue", "customer", "--company", "C-12"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(2, "revenue_get_customer", &json!({"company":"C-12"}));

    s.result(&json!({"items":[]}));
    let out = s
        .run(&[
            "revenue",
            "movements",
            "--kind",
            "churn",
            "--order",
            "largest",
            "--limit",
            "5",
            "--customer",
            "cus_1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        3,
        "revenue_list_movements",
        &json!({"kind":"churn","order":"largest","limit":5,"customer":"cus_1"}),
    );
}
