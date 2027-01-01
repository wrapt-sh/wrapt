//! `wrapt marketplace ...` and `wrapt plugin ...`: the requests each verb sends, the approval gates
//! (nothing is added or installed without the reviewed fingerprint or digest), the output and the
//! module code kept in errors.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use clap::Parser;
use serde_json::{Value, json};
use support::tools::ToolServer;
use wrapt_cli::cli::Cli;

const FP: &str = "SHA256:abc123fictional";

fn preview(keys: bool) -> Value {
    json!({
        "id": "acme-market", "name": "Acme Market", "url": "https://git.example/acme/market.git",
        "local": false, "index_commit": "c0ffee", "signed": keys,
        "keys": if keys { json!([{"fingerprint": FP, "key": "ssh-ed25519 AAAA"}]) } else { json!([]) },
        "plugins": [{"id": "notes-pack", "latest_version": "1.2.0", "kind": "skill-pack", "tier": "content"}],
    })
}

fn view() -> Value {
    json!({"id": "acme-market", "name": "Acme Market", "url": "https://git.example/acme/market.git",
        "trust": "verified", "signed": true, "plugin_count": 1})
}

fn plan() -> Value {
    json!({"marketplace": "acme-market", "plugin_id": "notes-pack", "version": "1.2.0",
        "plan_digest": "digest-1", "requires_approval": true, "widened": false})
}

fn problem(module_code: &str, details: &Value) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"code": "conflict", "status": 409, "title": "Conflict",
        "module_code": module_code, "details": details}),
    )
    .unwrap()
}

fn parses(args: &[&str]) -> bool {
    Cli::try_parse_from(std::iter::once("harness").chain(args.iter().copied())).is_ok()
}

#[test]
fn parsing_and_required_arguments() {
    for args in [
        vec!["marketplace", "add", "https://git.example/m.git"],
        vec![
            "marketplace",
            "add",
            "u",
            "--ref",
            "main",
            "--subdir",
            "d",
            "--approve-key",
            "a",
            "--approve-key",
            "b",
            "--accept-unsigned",
        ],
        vec!["marketplace", "list"],
        vec!["marketplace", "refresh", "m", "--approve-key", "a"],
        vec!["marketplace", "remove", "m"],
        vec!["plugin", "list"],
        vec!["plugin", "plan", "p@1.0.0", "--marketplace", "m"],
        vec![
            "plugin",
            "install",
            "p",
            "--marketplace",
            "m",
            "--approve",
            "d",
        ],
        vec!["plugin", "update", "p@2.0.0", "--approve", "d"],
        vec!["plugin", "upgrade", "p@2.0.0", "--approve", "d"],
        vec!["plugin", "purge", "p", "--confirm", "p"],
        vec!["plugin", "log", "p", "--lines", "50"],
        vec!["plugin", "pack", "folder", "--platform", "x", "--out", "d"],
        vec!["plugin", "remove", "p"],
        vec!["plugin", "content", "p"],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["marketplace", "add"],
        vec!["plugin", "plan", "p"],
        vec!["plugin", "install", "p"],
        vec!["plugin", "remove"],
        vec!["plugin", "content"],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn new_verbs_are_in_help_and_the_tools_listing_is_unchanged() {
    let server = ToolServer::start().await;
    let out = server.run(&["--help"]).await;
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("marketplace") && out.stdout.contains("plugin"));
    assert!(server.seen().is_empty());
}

#[tokio::test]
async fn add_without_approval_shows_the_preview_and_exits_6() {
    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&preview(true)).unwrap());
    let out = server
        .run(&[
            "marketplace",
            "add",
            "https://git.example/acme/market.git",
            "--ref",
            "v1",
            "--subdir",
            "idx",
        ])
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].target, "/api/v1/marketplaces:preview");
    assert_eq!(
        seen[0].body,
        json!({"url": "https://git.example/acme/market.git", "ref_name": "v1", "subdir": "idx"})
    );
    assert!(
        out.stderr.contains(FP) && out.stderr.contains("notes-pack"),
        "{out:?}"
    );
    assert!(
        out.stderr.contains(&format!("--approve-key {FP}")),
        "{out:?}"
    );
    assert!(out.stderr.contains("approval_required"), "{out:?}");

    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&preview(false)).unwrap());
    let out = server.run(&["marketplace", "add", "u"]).await;
    assert_eq!(out.code, 6);
    assert!(out.stderr.contains("--accept-unsigned"), "{out:?}");
}

#[tokio::test]
async fn add_with_the_fingerprint_or_accept_unsigned_posts() {
    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&preview(true)).unwrap());
    server.raw(200, &serde_json::to_vec(&view()).unwrap());
    let out = server
        .run(&["marketplace", "add", "u", "--approve-key", FP])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[1].target, "/api/v1/marketplaces");
    assert_eq!(seen[1].method, "POST");
    assert_eq!(seen[1].body["url"], "u");
    assert_eq!(seen[1].body["approved_fingerprints"], json!([FP]));
    assert_eq!(seen[1].body["accept_unsigned"], false);
    assert!(seen[1].headers.contains_key("idempotency-key"));
    assert_eq!(out.json()["id"], "acme-market");

    // A key the index does not list is not enough: every fingerprint must be approved.
    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&preview(true)).unwrap());
    let out = server
        .run(&["marketplace", "add", "u", "--approve-key", "SHA256:other"])
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    assert_eq!(server.seen().len(), 1);

    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&preview(false)).unwrap());
    server.raw(200, &serde_json::to_vec(&view()).unwrap());
    let out = server
        .run(&["marketplace", "add", "u", "--accept-unsigned"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[1].body["accept_unsigned"], true);
    assert_eq!(seen[1].body["approved_fingerprints"], json!([]));
}

#[tokio::test]
async fn list_refresh_and_remove() {
    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"items": [view()]})).unwrap(),
    );
    let out = server
        .run(&["--format", "table", "marketplace", "list"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(server.seen()[0].method, "GET");
    assert_eq!(server.seen()[0].target, "/api/v1/marketplaces");
    assert!(
        out.stdout.contains("acme-market") && out.stdout.contains("verified"),
        "{out:?}"
    );

    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&view()).unwrap());
    let out = server
        .run(&["marketplace", "refresh", "acme-market", "--approve-key", FP])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].target, "/api/v1/marketplaces/acme-market:refresh");
    assert_eq!(seen[0].body, json!({"approved_fingerprints": [FP]}));

    let server = ToolServer::start().await;
    server.raw(204, b"");
    let out = server.run(&["marketplace", "remove", "acme-market"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        server.seen()[0].target,
        "/api/v1/marketplaces/acme-market:remove"
    );
}

/// The cells of a table's line that has `name`, by the title of their column.
fn cells(table: &str, name: &str) -> std::collections::BTreeMap<String, String> {
    let titles = table.lines().next().unwrap();
    let line = table.lines().find(|l| l.contains(name)).expect(table);
    let starts: Vec<usize> = titles
        .char_indices()
        .filter(|(at, c)| *c != ' ' && (*at == 0 || titles[..*at].ends_with("  ")))
        .map(|(at, _)| at)
        .collect();
    let part = |text: &str, at: usize| {
        let end = starts.iter().find(|next| **next > at);
        let end = end.map_or(text.len(), |end| (*end).min(text.len()));
        text.get(at..end).unwrap_or("").trim().to_owned()
    };
    let named = starts.iter().map(|at| (part(titles, *at), part(line, *at)));
    named.collect()
}

#[tokio::test]
async fn a_list_says_when_it_was_checked_and_what_is_new_or_withdrawn() {
    let server = ToolServer::start().await;
    let mut old = view();
    old["last_check"] = json!({"at": "2026-12-31T04:41:00Z",
        "problem": {"code": "index_older", "message": "older than the list it has"}});
    let official = json!({"id": "wrapt-official", "name": "Wrapt", "trust": "first-party",
        "url": "https://github.com/wrapt-sh/marketplace", "signed": true, "plugin_count": 0,
        "unavailable": "no_keys"});
    let list = json!({"items": [official, old]});
    server.raw(200, &serde_json::to_vec(&list).unwrap());
    let out = server
        .run(&["--format", "table", "marketplace", "list"])
        .await;
    let row = cells(&out.stdout, "acme-market");
    assert_eq!(row["LAST CHECK"], "2026-12-31T04:41:00Z", "{out:?}");
    assert_eq!(row["PROBLEM"], "index_older", "{out:?}");
    assert_eq!(row["UNAVAILABLE"], "", "{out:?}");
    let row = cells(&out.stdout, "wrapt-official");
    assert_eq!(row["UNAVAILABLE"], "no_keys", "{out:?}");

    let server = ToolServer::start().await;
    let plugin = |id: &str, more: Value| {
        let mut one = json!({"id": id, "name": id, "version": "1.2.0", "state": "enabled",
            "tier": "content", "marketplace": "acme-market"});
        one.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        one
    };
    let list = json!({"items": [
        plugin("notes-pack", json!({"update": "1.3.0", "withdrawn": true})),
        plugin("dark-theme", json!({})),
    ]});
    server.raw(200, &serde_json::to_vec(&list).unwrap());
    let out = server.run(&["--format", "table", "plugin", "list"]).await;
    let row = cells(&out.stdout, "notes-pack");
    assert_eq!((&*row["UPDATE"], &*row["WITHDRAWN"]), ("1.3.0", "true"));
    let row = cells(&out.stdout, "dark-theme");
    assert_eq!((&*row["UPDATE"], &*row["WITHDRAWN"]), ("", ""));
}

#[tokio::test]
async fn refresh_with_changed_keys_keeps_the_module_code() {
    let server = ToolServer::start().await;
    server.raw(
        409,
        &problem(
            "marketplace_keys_changed",
            &json!({"keys": [{"fingerprint": FP}]}),
        ),
    );
    let out = server.run(&["marketplace", "refresh", "m"]).await;
    assert_eq!(out.code, 6);
    assert!(
        out.stderr.contains("marketplace_keys_changed") && out.stderr.contains(FP),
        "{out:?}"
    );
}

#[tokio::test]
async fn plugin_list_plan_and_remove() {
    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"items": [
        {"id": "notes-pack", "name": "Notes pack", "version": "1.2.0", "state": "enabled",
         "tier": "content", "marketplace": "acme-market"}]}))
        .unwrap(),
    );
    let out = server.run(&["--format", "table", "plugin", "list"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(server.seen()[0].target, "/api/v1/plugins");
    assert!(
        out.stdout.contains("notes-pack") && out.stdout.contains("enabled"),
        "{out:?}"
    );

    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&plan()).unwrap());
    let out = server
        .run(&[
            "plugin",
            "plan",
            "notes-pack@1.2.0",
            "--marketplace",
            "acme-market",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].target, "/api/v1/plugins:plan");
    assert_eq!(
        seen[0].body,
        json!({"marketplace": "acme-market", "id": "notes-pack", "version": "1.2.0"})
    );
    assert_eq!(out.json()["plan_digest"], "digest-1");

    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"id": "notes-pack", "state": "removed"})).unwrap(),
    );
    let out = server.run(&["plugin", "remove", "notes-pack"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(server.seen()[0].target, "/api/v1/plugins/notes-pack:remove");
}

#[tokio::test]
async fn plugin_content_reads_the_registered_pieces() {
    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"plugin_id": "acme-harness", "shadowed": false,
            "pieces": {"skills": []}, "dropped": [], "unmet": []}))
        .unwrap(),
    );
    let out = server.run(&["plugin", "content", "acme-harness"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].method, reqwest::Method::GET);
    assert_eq!(seen[0].target, "/api/v1/plugins/acme-harness/content");
    assert_eq!(out.json()["shadowed"], false);
}

#[tokio::test]
async fn install_without_approve_prints_the_plan_and_exits_6() {
    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&plan()).unwrap());
    let out = server
        .run(&[
            "plugin",
            "install",
            "notes-pack",
            "--marketplace",
            "acme-market",
        ])
        .await;
    assert_eq!(out.code, 6, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].target, "/api/v1/plugins:plan");
    assert_eq!(
        seen[0].body,
        json!({"marketplace": "acme-market", "id": "notes-pack"})
    );
    assert!(out.stderr.contains("digest-1"), "{out:?}");
    assert!(
        out.stderr.contains(
            "wrapt plugin install notes-pack --marketplace acme-market --approve digest-1"
        ),
        "{out:?}"
    );
}

#[tokio::test]
async fn install_with_approve_posts_the_digest() {
    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"outcome": "installed", "plugin": {"id": "notes-pack"}}))
            .unwrap(),
    );
    let out = server
        .run(&[
            "plugin",
            "install",
            "notes-pack@1.2.0",
            "--marketplace",
            "acme-market",
            "--approve",
            "digest-1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].target, "/api/v1/plugins:install");
    assert_eq!(
        seen[0].body,
        json!({"marketplace": "acme-market", "id": "notes-pack", "version": "1.2.0", "approve": "digest-1"})
    );
    assert!(seen[0].headers.contains_key("idempotency-key"));
}

#[tokio::test]
async fn upgrade_review_required_prints_the_plan_and_the_hint() {
    let server = ToolServer::start().await;
    server.raw(409, &problem("permission_review_required", &plan()));
    let out = server.run(&["plugin", "upgrade", "notes-pack@1.2.0"]).await;
    assert_eq!(out.code, 6, "{out:?}");
    assert_eq!(
        server.seen()[0].target,
        "/api/v1/plugins/notes-pack:upgrade"
    );
    assert_eq!(server.seen()[0].body, json!({"version": "1.2.0"}));
    assert!(
        out.stderr.contains("permission_review_required") && out.stderr.contains("digest-1"),
        "{out:?}"
    );
    assert!(
        out.stderr
            .contains("wrapt plugin update notes-pack@1.2.0 --approve digest-1"),
        "{out:?}"
    );

    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"outcome": "installed"})).unwrap(),
    );
    let out = server
        .run(&["plugin", "upgrade", "notes-pack", "--approve", "digest-1"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(server.seen()[0].body, json!({"approve": "digest-1"}));
}

/// A program runs with the rights of the server: whoever approves one has read that first, from
/// whichever command the digest comes.
#[tokio::test]
async fn a_program_is_not_approved_without_the_warning() {
    let warning = "This plugin is a program. It runs on this server's computer with the server's \
                   rights. What you approve limits what it may do in Wrapt, not on the computer.";
    let program = || {
        let mut plan = plan();
        plan["tier"] = json!("process");
        plan
    };
    let commands = [
        vec!["plugin", "plan", "notes-pack", "--marketplace", "m"],
        vec!["plugin", "install", "notes-pack", "--marketplace", "m"],
        // The plan changed since the approval: the answer has a new digest.
        vec![
            "plugin",
            "install",
            "notes-pack",
            "--marketplace",
            "m",
            "--approve",
            "old",
        ],
        vec!["plugin", "update", "notes-pack"],
        vec!["plugin", "update", "notes-pack", "--approve", "old"],
    ];
    for command in commands {
        for (plan, warned) in [(program(), true), (plan(), false)] {
            let server = ToolServer::start().await;
            if command[1] == "update" || command.contains(&"--approve") {
                server.raw(409, &problem("permission_review_required", &plan));
            } else {
                server.raw(200, &serde_json::to_vec(&plan).unwrap());
            }
            let out = server.run(&command).await;
            let (said, field) = if command[1] == "plan" {
                (out.json(), "warning")
            } else {
                (serde_json::from_str(&out.stderr).unwrap(), "hint")
            };
            let said = said[field].as_str().unwrap_or_default();
            assert_eq!(said.starts_with(warning), warned, "{command:?}: {out:?}");
            assert_eq!(
                said.ends_with("--approve digest-1"),
                command[1] != "plan",
                "{command:?}: {out:?}"
            );
            assert_eq!(
                said.contains("is a program"),
                warned,
                "{command:?}: {out:?}"
            );
        }
    }
}

#[tokio::test]
async fn other_refusals_keep_their_module_code() {
    let server = ToolServer::start().await;
    server.raw(409, &problem("plugin_not_removable", &Value::Null));
    let out = server.run(&["plugin", "remove", "notes"]).await;
    assert_eq!(out.code, 6);
    assert!(out.stderr.contains("plugin_not_removable"), "{out:?}");
}

// ---- wrapt plugin service (PL8) ----

#[test]
fn service_verbs_parse_and_need_their_arguments() {
    for args in [
        vec!["plugin", "service", "credentials", "acme-sync"],
        vec!["plugin", "service", "health", "acme-sync"],
        vec!["plugin", "service", "deliveries", "acme-sync"],
        vec![
            "plugin",
            "service",
            "deliveries",
            "acme-sync",
            "--status",
            "dead",
            "--cursor",
            "c",
            "--limit",
            "5",
        ],
        vec!["plugin", "service", "retry", "acme-sync", "0192-delivery"],
        vec!["plugin", "service", "refresh-tools", "acme-sync"],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["plugin", "service"],
        vec!["plugin", "service", "credentials"],
        vec!["plugin", "service", "retry", "acme-sync"],
        vec![
            "plugin",
            "service",
            "deliveries",
            "acme-sync",
            "--limit",
            "x",
        ],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn service_credentials_health_and_refresh_send_the_routes() {
    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(
            &json!({"id": "acme-sync", "credentials": {"token": "hrn_plg_fictional"}}),
        )
        .unwrap(),
    );
    let out = server
        .run(&["plugin", "service", "credentials", "acme-sync"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].method, reqwest::Method::POST);
    assert_eq!(
        seen[0].target,
        "/api/v1/plugins/acme-sync:rotateCredentials"
    );
    assert!(seen[0].headers.contains_key("idempotency-key"));
    assert_eq!(out.json()["credentials"]["token"], "hrn_plg_fictional");

    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(
            &json!({"status": "healthy", "endpoint": "http://127.0.0.1:9", "warnings": []}),
        )
        .unwrap(),
    );
    let out = server
        .run(&["plugin", "service", "health", "acme-sync"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].method, reqwest::Method::GET);
    assert_eq!(seen[0].target, "/api/v1/plugins/acme-sync/service");
    assert_eq!(out.json()["status"], "healthy");

    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"tools": ["acme-sync.lookup"], "warnings": []})).unwrap(),
    );
    let out = server
        .run(&["plugin", "service", "refresh-tools", "acme-sync"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].method, reqwest::Method::POST);
    assert_eq!(seen[0].target, "/api/v1/plugins/acme-sync:refreshTools");
    assert!(seen[0].headers.contains_key("idempotency-key"));
}

#[tokio::test]
async fn service_deliveries_filter_and_retry() {
    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"items": [
            {"id": "d-1", "event_type": "gadgets.gadget.updated", "status": "dead", "attempts": 6,
             "last_status": 500, "next_attempt_at": null}], "next_cursor": null}))
        .unwrap(),
    );
    let out = server
        .run(&[
            "--format",
            "table",
            "plugin",
            "service",
            "deliveries",
            "acme-sync",
            "--status",
            "dead",
            "--limit",
            "5",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        server.seen()[0].target,
        "/api/v1/plugins/acme-sync/deliveries?status=dead&limit=5"
    );
    assert!(
        out.stdout.contains("d-1") && out.stdout.contains("dead"),
        "{out:?}"
    );

    let server = ToolServer::start().await;
    server.raw(
        200,
        &serde_json::to_vec(&json!({"id": "d-1", "status": "pending"})).unwrap(),
    );
    let out = server
        .run(&["plugin", "service", "retry", "acme-sync", "d-1"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].method, reqwest::Method::POST);
    assert_eq!(
        seen[0].target,
        "/api/v1/plugins/acme-sync/deliveries/d-1:retry"
    );
    assert_eq!(out.json()["status"], "pending");

    // No filter, no query string.
    let server = ToolServer::start().await;
    server.raw(200, &serde_json::to_vec(&json!({"items": []})).unwrap());
    let out = server
        .run(&["plugin", "service", "deliveries", "acme-sync"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        server.seen()[0].target,
        "/api/v1/plugins/acme-sync/deliveries"
    );
}

#[tokio::test]
async fn purge_shows_what_goes_and_needs_the_id_again() {
    let server = ToolServer::start().await;
    server.raw(200, b"{\"directory\": null}");
    let out = server.run(&["plugin", "purge", "counters"]).await;
    assert_eq!(out.code, 6, "{out:?}");
    assert_eq!(
        server.seen()[0].target,
        "/api/v1/plugins/counters/purge-preview"
    );
    assert!(
        out.stderr
            .contains("wrapt plugin purge counters --confirm counters"),
        "{out:?}"
    );

    let server = ToolServer::start().await;
    server.raw(200, b"{\"id\": \"counters\", \"state\": \"purged\"}");
    let out = server
        .run(&["plugin", "purge", "counters", "--confirm", "counters"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = server.seen();
    assert_eq!(seen[0].target, "/api/v1/plugins/counters:purge");
    assert_eq!(seen[0].body, json!({"confirm": "counters"}));
}

#[tokio::test]
async fn log_prints_the_lines() {
    let server = ToolServer::start().await;
    server.raw(200, b"{\"lines\": [\"one\", \"two\"]}");
    let out = server
        .run(&["--format", "table", "plugin", "log", "counters"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(
        server.seen()[0].target,
        "/api/v1/plugins/counters/log?lines=200"
    );
    assert_eq!(out.stdout.trim_end(), "one\ntwo");
}

#[tokio::test]
async fn pack_needs_no_server_and_says_what_is_wrong_or_what_the_index_needs() {
    let server = ToolServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("package");
    let example =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/counters/package");
    std::fs::create_dir_all(folder.join("migrations")).unwrap();
    for file in ["wrapt-plugin.json", "LICENSE", "THIRD_PARTY_NOTICES.md"] {
        std::fs::copy(example.join(file), folder.join(file)).unwrap();
    }
    let args = |folder: &std::path::Path, out: &std::path::Path| {
        [
            "plugin",
            "pack",
            "--platform",
            "x86_64-unknown-linux-gnu",
            "--out",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain([out.display().to_string(), folder.display().to_string()])
        .collect::<Vec<_>>()
    };
    let words = args(&folder, dir.path());
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let out = server.run(&words).await;
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains("bin/wrapt-plugin-counters is missing"),
        "{out:?}"
    );

    std::fs::create_dir_all(folder.join("bin")).unwrap();
    std::fs::write(folder.join("bin/wrapt-plugin-counters"), "#!/bin/sh\n").unwrap();
    std::fs::write(
        folder.join("migrations/20261231120000_bad.sql"),
        "DELETE FROM identity.\"user\";",
    )
    .unwrap();
    let out = server.run(&words).await;
    assert_ne!(out.code, 0);
    assert!(out.stderr.contains("20261231120000_bad.sql"), "{out:?}");

    std::fs::remove_file(folder.join("migrations/20261231120000_bad.sql")).unwrap();
    let out = server.run(&words).await;
    assert_eq!(out.code, 0, "{out:?}");
    let packed: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(packed["sha256"].as_str().unwrap().len(), 64);
    assert!(
        dir.path()
            .join("counters-1.0.0-x86_64-unknown-linux-gnu.zip")
            .is_file()
    );
    assert!(server.seen().is_empty(), "no server was asked");
}
