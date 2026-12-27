//! CRM commands: parsing, the tool or endpoint each one calls, export bytes and exit codes.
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
fn crm_parsing_and_required_arguments() {
    for args in [
        vec!["crm", "board"],
        vec!["crm", "board", "--q", "owner:@me", "--limit", "5"],
        vec!["crm", "stage-hints"],
        vec!["crm", "company", "show", "C-12"],
        vec!["crm", "company", "search"],
        vec![
            "crm",
            "company",
            "search",
            "stage:demo",
            "--text",
            "kestrel",
        ],
        vec!["crm", "company", "create", "Kestrel Robotics"],
        vec![
            "crm",
            "company",
            "create",
            "Kestrel Robotics",
            "--website",
            "kestrel.example",
            "--create-deal",
        ],
        vec!["crm", "deal", "move", "D-40", "--stage", "demo"],
        vec![
            "crm",
            "deal",
            "move",
            "D-40",
            "--stage",
            "lost",
            "--lost-reason",
            "Building in-house",
        ],
        vec![
            "crm",
            "next-action",
            "set",
            "D-40",
            "--kind",
            "follow_up",
            "--due",
            "2026-10-24",
        ],
        vec!["crm", "export", "--format", "csv", "--entity", "companies"],
        vec!["crm", "export", "--entity", "contacts"],
        vec!["crm", "export", "--entity", "deals"],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["crm"],
        vec!["crm", "company"],
        vec!["crm", "company", "show"],
        vec!["crm", "company", "create"],
        vec!["crm", "deal", "move", "D-40"],
        vec!["crm", "deal", "move", "--stage", "demo"],
        vec!["crm", "next-action", "set", "D-40", "--kind", "follow_up"],
        vec![
            "crm",
            "next-action",
            "set",
            "D-40",
            "--kind",
            "call",
            "--due",
            "2026-10-24",
        ],
        vec![
            "crm",
            "next-action",
            "set",
            "D-40",
            "--kind",
            "meeting",
            "--due",
            "tomorrow",
        ],
        vec!["crm", "export"],
        vec!["crm", "export", "--entity", "people"],
        vec!["crm", "export", "--entity", "deals", "--format", "xlsx"],
        vec!["crm", "import", "toucan"],
        vec!["crm", "board", "--limit", "0"],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn crm_help_names_each_tool_and_the_export_endpoint() {
    let s = ToolServer::start().await;
    for (command, needle) in [
        (vec!["crm", "board"], "crm.search"),
        (vec!["crm", "stage-hints"], "stage_hints"),
        (vec!["crm", "company", "show"], "crm.get_company"),
        (vec!["crm", "company", "search"], "crm.search"),
        (vec!["crm", "company", "create"], "crm.upsert_company"),
        (vec!["crm", "deal", "move"], "crm.update_stage"),
        (vec!["crm", "next-action", "set"], "crm.set_next_action"),
        (vec!["crm", "export"], "/api/v1/crm/export"),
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
async fn board_asks_for_the_board_view() {
    let s = ToolServer::start().await;
    let result = json!({"items": [], "next_cursor": null, "truncated": false,
        "board": {"pipeline": "sales", "currency": "USD", "stages": []}});
    s.result(&result);
    let out = s.run(&["crm", "board"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(0, "crm_search", &json!({"view": "board"}));
    s.result(&result);
    let out = s
        .run(&["crm", "board", "--q", "owner:@me", "--limit", "5"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "crm_search",
        &json!({"view": "board", "q": "owner:@me", "limit": 5}),
    );
}

#[tokio::test]
async fn stage_hints_ask_for_the_stage_hints_view() {
    let s = ToolServer::start().await;
    let result = json!({"items": [], "next_cursor": null, "truncated": false,
        "stage_hints": {"pipeline": "sales", "items": [
            {"stage": "demo", "suggested_pct": null, "closed": 3, "won": 1, "min_closed": 20, "window_months": 12}]}});
    s.result(&result);
    let out = s.run(&["crm", "stage-hints"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), result);
    s.assert_call(0, "crm_search", &json!({"view": "stage_hints"}));
}

fn company() -> Value {
    json!({"key": "C-12", "name": "Kestrel Robotics", "status": "active", "version": 4,
        "owner": {"id": "019aa000-0000-7000-8000-000000000001", "name": "Maya Example"},
        "relationship": "prospect", "truncated": false})
}

#[tokio::test]
async fn company_show_search_and_create_call_their_tools() {
    let s = ToolServer::start().await;
    s.result(&company());
    let out = s.run(&["crm", "company", "show", "C-12"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), company());
    s.assert_call(0, "crm_get_company", &json!({"company": "C-12"}));

    let rows = json!({"items": [{"key": "C-12", "name": "Kestrel Robotics", "stage": "demo",
        "relationship": "prospect", "primary_domain": "kestrel.example",
        "owner": {"id": "019aa000-0000-7000-8000-000000000001", "name": "Maya Example"}}],
        "next_cursor": "next-page", "truncated": true});
    s.result(&rows);
    let out = s
        .run(&[
            "crm",
            "company",
            "search",
            "stage:demo",
            "--text",
            "kestrel",
            "--limit",
            "3",
            "--cursor",
            "previous",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), rows);
    s.assert_call(
        1,
        "crm_search",
        &json!({"q": "stage:demo", "text": "kestrel", "limit": 3, "cursor": "previous"}),
    );
    s.result(&rows);
    let out = s
        .run(&["crm", "company", "search", "--format", "table"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let header: Vec<_> = out
        .stdout
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .collect();
    assert_eq!(
        header,
        ["KEY", "NAME", "STAGE", "OWNER", "RELATIONSHIP", "DOMAIN"]
    );
    assert!(out.stdout.contains("Maya Example") && out.stdout.contains("--cursor next-page"));
    assert!(!out.stdout.contains("019aa000"));
    s.assert_call(2, "crm_search", &json!({}));

    s.result(&json!({"status": "applied", "ref": "C-13", "version": 1}));
    let out = s
        .run(&[
            "crm",
            "company",
            "create",
            "Tessellate AI",
            "--website",
            "tessellate.example",
            "--owner",
            "019aa000-0000-7000-8000-000000000001",
            "--source",
            "Referral",
            "--create-deal",
            "--reason",
            "Met at a conference",
            "--idempotency-key",
            "k-1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["ref"], "C-13");
    s.assert_call(
        3,
        "crm_upsert_company",
        &json!({"name": "Tessellate AI", "website": "tessellate.example",
            "owner": "019aa000-0000-7000-8000-000000000001", "source": "Referral",
            "create_deal": true, "reason": "Met at a conference", "idempotency_key": "k-1"}),
    );
    // Without a key, a fresh UUIDv7 is generated.
    s.result(&json!({"status": "applied", "ref": "C-14", "version": 1}));
    let out = s.run(&["crm", "company", "create", "Driftwood CMS"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    let args = &seen[4].body["params"]["arguments"];
    assert_eq!(args["name"], "Driftwood CMS");
    assert_uuid_v7(&args["idempotency_key"]);
}

#[tokio::test]
async fn deal_move_reads_the_version_then_writes_it() {
    let s = ToolServer::start().await;
    s.raw(
        200,
        &serde_json::to_vec(&json!({"key": "D-40", "version": 6, "stage": "contacted"})).unwrap(),
    );
    s.result(&json!({"status": "applied", "ref": "D-40", "version": 7}));
    let out = s
        .run(&[
            "crm",
            "deal",
            "move",
            "D-40",
            "--stage",
            "demo",
            "--reason",
            "Booked a demo",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["version"], 7);
    let seen = s.seen();
    assert_eq!(seen[0].method, reqwest::Method::GET);
    assert_eq!(seen[0].target, "/api/v1/deals/D-40");
    assert_eq!(seen[0].headers["authorization"], "Bearer hrn_pat_fictional");
    let args = &seen[1].body["params"]["arguments"];
    assert_eq!(seen[1].body["params"]["name"], "crm_update_stage");
    assert_eq!(args["deal"], "D-40");
    assert_eq!(args["stage"], "demo");
    assert_eq!(args["expected_version"], 6);
    assert_eq!(args["reason"], "Booked a demo");
    assert_uuid_v7(&args["idempotency_key"]);

    // A given version needs no read; the lost reason travels.
    s.result(&json!({"status": "proposed", "proposal": "PC-9", "review_url": "/review/PC-9"}));
    let out = s
        .run(&[
            "crm",
            "deal",
            "move",
            "D-40",
            "--stage",
            "lost",
            "--lost-reason",
            "Building in-house",
            "--expected-version",
            "7",
            "--idempotency-key",
            "k-2",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["proposal"], "PC-9");
    assert_eq!(s.seen().len(), 3);
    s.assert_call(
        2,
        "crm_update_stage",
        &json!({"deal": "D-40", "stage": "lost", "lost_reason": "Building in-house",
            "expected_version": 7, "idempotency_key": "k-2"}),
    );
}

#[tokio::test]
async fn next_action_set_sends_kind_due_and_title() {
    let s = ToolServer::start().await;
    s.result(&json!({"status": "applied", "ref": "D-40", "version": 8}));
    let out = s
        .run(&[
            "crm",
            "next-action",
            "set",
            "D-40",
            "--kind",
            "follow_up",
            "--due",
            "2026-10-24",
            "--title",
            "Send the pilot terms",
            "--idempotency-key",
            "k-3",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "crm_set_next_action",
        &json!({"deal": "D-40", "kind": "follow_up", "due": "2026-10-24",
            "title": "Send the pilot terms", "idempotency_key": "k-3"}),
    );
}

#[tokio::test]
async fn export_writes_the_rest_bytes_to_stdout() {
    let s = ToolServer::start().await;
    for (entity, body) in [
        ("companies", "key,name\r\nC-1,Kestrel Robotics\r\n"),
        (
            "contacts",
            "key,name,email\r\nP-1,Jonas Reyes,j\u{2022}\u{2022}\u{2022}@kestrel.example\r\n",
        ),
        ("deals", "key,stage\r\nD-1,demo"),
    ] {
        s.raw(200, body.as_bytes());
        let out = s
            .run(&["crm", "export", "--format", "csv", "--entity", entity])
            .await;
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(out.stdout, body);
        let req = s.seen().last().unwrap().clone();
        assert_eq!(req.method, reqwest::Method::GET);
        assert_eq!(req.target, format!("/api/v1/crm/export?entity={entity}"));
        assert_eq!(req.headers["authorization"], "Bearer hrn_pat_fictional");
    }
    // The global --format does not change the bytes.
    s.raw(200, b"a,b\r\n");
    let out = s
        .run(&["--format", "json", "crm", "export", "--entity", "deals"])
        .await;
    assert_eq!(out.stdout, "a,b\r\n");
}

#[tokio::test]
async fn tool_and_export_failures_use_the_exit_table() {
    let s = ToolServer::start().await;
    for (code, exit) in [("forbidden", 5), ("not_found", 4), ("version_conflict", 6)] {
        s.error(code);
        let out = s.run(&["crm", "company", "show", "C-12"]).await;
        assert_eq!(out.code, exit, "{code}: {out:?}");
        assert_eq!(out.error()["code"], code);
    }
    for (status, exit, code) in [(403, 5, "forbidden"), (401, 3, "unauthenticated")] {
        s.raw(
            status,
            &serde_json::to_vec(&json!({"code": code, "title": "Fictional", "status": status}))
                .unwrap(),
        );
        let out = s.run(&["crm", "export", "--entity", "deals"]).await;
        assert_eq!(out.code, exit, "{status}: {out:?}");
        assert!(out.stdout.is_empty());
    }
    // A usage error exits 2 before any request.
    let before = s.seen().len();
    let out = s.run(&["crm", "export"]).await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), before);
}
