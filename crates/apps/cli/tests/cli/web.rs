//! Web analytics commands: parsing, wire arguments and output of the `web` tools.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::json;
use support::tools::ToolServer;
use wrapt_cli::cli::Cli;

#[test]
fn web_parsing_and_required_arguments() {
    for args in [
        vec!["web", "query", "acme-web"],
        vec![
            "web",
            "query",
            "acme-web",
            "--range",
            "7d",
            "--compare",
            "none",
        ],
        vec![
            "web",
            "query",
            "acme-web",
            "--from",
            "2026-10-01",
            "--to",
            "2026-10-07",
            "--filter",
            "country:eq:DE",
            "--filter",
            "os:eq:Linux",
            "--sessions-by",
            "channel",
            "--limit",
            "5",
        ],
        vec!["web", "events", "acme-web"],
        vec!["web", "companies", "acme-web"],
        vec!["web", "companies"],
        vec![
            "web",
            "companies",
            "acme-web",
            "--range",
            "90d",
            "--identified-by",
            "account",
            "--crm",
            "out",
            "--limit",
            "20",
        ],
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("harness").chain(args.clone())).is_ok(),
            "{args:?}"
        );
    }
    for args in [
        vec!["web"],
        vec!["web", "query"],
        vec!["web", "events"],
        vec!["web", "query", "acme-web", "--range", "1y"],
        vec!["web", "companies", "--crm", "maybe"],
        vec!["web", "companies", "--identified-by", "guess"],
        vec!["web", "companies", "--limit", "501"],
        vec![
            "web",
            "query",
            "acme-web",
            "--range",
            "7d",
            "--from",
            "2026-10-01",
        ],
        vec!["web", "query", "acme-web", "--from", "2026-10-01"],
        vec!["web", "query", "acme-web", "--compare", "sometimes"],
        vec!["web", "query", "acme-web", "--limit", "0"],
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
        ("query", "web.query"),
        ("events", "web.describe"),
        ("companies", "web.company_visits"),
    ] {
        let out = s.run(&["web", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(tool), "{out:?}");
    }
    assert!(s.seen().is_empty());
}

#[tokio::test]
async fn query_sends_the_range_filters_and_breakdown() {
    let s = ToolServer::start().await;
    let result = json!({"property":"acme-web","tiles":{"visitors":{"value":5,"previous":null}}});
    s.result(&result);
    let out = s
        .run(&[
            "web",
            "query",
            "acme-web",
            "--range",
            "7d",
            "--compare",
            "none",
            "--filter",
            "country:eq:DE",
            "--filter",
            "os:eq:Linux",
            "--sessions-by",
            "channel",
            "--limit",
            "5",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(
        0,
        "web_query",
        &json!({"property":"acme-web","range":"7d","compare":"none",
            "filters":["country:eq:DE","os:eq:Linux"],"sessions_by":"channel","limit":5}),
    );
    s.result(&result);
    let out = s
        .run(&[
            "web",
            "query",
            "acme-web",
            "--from",
            "2026-10-01",
            "--to",
            "2026-10-07",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "web_query",
        &json!({"property":"acme-web","from":"2026-10-01","to":"2026-10-07"}),
    );
}

#[tokio::test]
async fn events_lists_the_described_events_as_a_table() {
    let s = ToolServer::start().await;
    s.result(&json!({"property":"acme-web","items":[
        {"name":"$pageview","title":"$pageview","kind":"auto","count_7d":6,"goals":[]},
        {"name":"signup_completed","title":"signup_completed","kind":"custom","count_7d":2,"goals":["signed_up"]}]}));
    let out = s
        .run(&["web", "events", "acme-web", "--format", "table"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        out.stdout
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>(),
        ["NAME", "KIND", "LAST", "7D"]
    );
    assert!(out.stdout.contains("signup_completed"), "{out:?}");
    s.assert_call(
        0,
        "web_describe",
        &json!({"kind":"events","property":"acme-web"}),
    );
}

#[tokio::test]
async fn companies_lists_the_visiting_companies_as_a_table() {
    let s = ToolServer::start().await;
    s.result(
        &json!({"property":"acme-web","hidden_count":1,"has_data":true,"rows":[
        {"name":"Kestrel Robotics","crm_ref":"C-1","domain":"kestrel-robotics.example",
         "people":2,"pageviews":4,"last_seen":"2026-10-21T11:00:00Z"},
        {"name":"unknown-biz.example","crm_ref":null,"domain":"unknown-biz.example",
         "people":1,"pageviews":2,"last_seen":"2026-10-22T13:30:00Z"}]}),
    );
    let out = s
        .run(&[
            "web",
            "companies",
            "acme-web",
            "--range",
            "90d",
            "--identified-by",
            "account",
            "--crm",
            "in",
            "--limit",
            "20",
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
        ["COMPANY", "CRM", "PEOPLE", "PAGEVIEWS", "LAST"]
    );
    assert!(out.stdout.contains("Kestrel Robotics"), "{out:?}");
    assert!(out.stdout.contains("unknown-biz.example"), "{out:?}");
    s.assert_call(
        0,
        "web_company_visits",
        &json!({"property":"acme-web","range":"90d","identified_by":"account","crm":"in","limit":20}),
    );
    // Without a property the tool picks the only web property.
    s.result(&json!({"rows":[]}));
    let out = s.run(&["web", "companies"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(1, "web_company_visits", &json!({}));
}
