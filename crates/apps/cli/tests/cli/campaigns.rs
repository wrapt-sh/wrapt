//! Campaigns commands: parsing, the tool each one calls and the arguments it sends.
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
fn campaigns_parsing_and_required_arguments() {
    for args in [
        vec!["campaigns", "list"],
        vec![
            "campaigns",
            "list",
            "--status",
            "live,planned",
            "--mine",
            "--limit",
            "5",
        ],
        vec!["campaign", "get", "MC-1"],
        vec!["campaigns", "performance", "MC-1"],
        vec!["campaigns", "leads", "MC-1", "--include-retracted"],
        vec!["campaigns", "spend", "MC-1", "--limit", "10"],
        vec!["campaigns", "create", "Spring webinar"],
        vec!["campaigns", "create", "--plan-file", "-"],
        vec![
            "campaigns",
            "update",
            "MC-1",
            "--version",
            "2",
            "--name",
            "X",
        ],
        vec!["campaigns", "launch", "MC-1", "--version", "3"],
        vec![
            "campaigns",
            "stop",
            "MC-1",
            "--version",
            "3",
            "--stop-reason",
            "budget",
            "--open-tasks",
            "keep",
        ],
        vec!["campaigns", "add-task", "MC-1", "--title", "Write copy"],
        vec!["campaigns", "add-task", "MC-1", "--file", "tasks.json"],
        vec![
            "campaigns",
            "create-link",
            "MC-1",
            "--url",
            "https://kestrel.example/x",
            "--utm-source",
            "newsletter",
            "--utm-medium",
            "email",
        ],
        vec![
            "campaigns",
            "record-readout",
            "MC-1",
            "--window",
            "launch_30",
            "--text",
            "ok",
        ],
        vec![
            "campaigns",
            "record-spend",
            "MC-1",
            "--date",
            "2026-11-01",
            "--amount-minor",
            "5000",
            "--currency",
            "USD",
        ],
        vec!["campaigns", "link-lead", "MC-1", "--person", "P-12"],
        vec![
            "campaigns",
            "unlink-lead",
            "MC-1",
            "--person",
            "P-12",
            "--retract-reason",
            "wrong",
        ],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["campaigns"],
        vec!["campaigns", "get"],
        vec!["campaigns", "create"],
        vec![
            "campaigns",
            "create",
            "X",
            "--plan-file",
            "p.json",
            "--audience",
            "a",
        ],
        vec!["campaigns", "update", "MC-1"],
        vec!["campaigns", "launch", "MC-1"],
        vec![
            "campaigns",
            "stop",
            "MC-1",
            "--version",
            "1",
            "--stop-reason",
            "boredom",
            "--open-tasks",
            "keep",
        ],
        vec![
            "campaigns",
            "stop",
            "MC-1",
            "--version",
            "1",
            "--stop-reason",
            "budget",
        ],
        vec!["campaigns", "add-task", "MC-1"],
        vec![
            "campaigns",
            "add-task",
            "MC-1",
            "--title",
            "a",
            "--file",
            "f",
        ],
        vec![
            "campaigns",
            "create-link",
            "MC-1",
            "--url",
            "https://x.example",
        ],
        vec![
            "campaigns",
            "record-readout",
            "MC-1",
            "--window",
            "week",
            "--text",
            "x",
        ],
        vec![
            "campaigns",
            "record-spend",
            "MC-1",
            "--date",
            "2026-11-01",
            "--amount-minor",
            "1",
            "--currency",
            "usd",
        ],
        vec!["campaigns", "link-lead", "MC-1", "--person", "12"],
        vec!["campaigns", "unlink-lead", "MC-1", "--person", "P-12"],
        vec!["campaigns", "delete", "MC-1"],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn help_names_each_tool() {
    let s = ToolServer::start().await;
    for (command, needle) in [
        (vec!["campaigns", "list"], "campaigns.list"),
        (vec!["campaigns", "get"], "campaigns.get"),
        (vec!["campaigns", "performance"], "campaigns.performance"),
        (vec!["campaigns", "leads"], "campaigns.leads"),
        (vec!["campaigns", "spend"], "campaigns.spend"),
        (vec!["campaigns", "create"], "campaigns.create"),
        (vec!["campaigns", "update"], "campaigns.update"),
        (vec!["campaigns", "launch"], "campaigns.launch"),
        (vec!["campaigns", "stop"], "campaigns.stop"),
        (vec!["campaigns", "add-task"], "campaigns.add_task"),
        (vec!["campaigns", "create-link"], "campaigns.create_link"),
        (
            vec!["campaigns", "record-readout"],
            "campaigns.record_readout",
        ),
        (vec!["campaigns", "record-spend"], "campaigns.record_spend"),
        (vec!["campaigns", "link-lead"], "campaigns.link_lead"),
        (vec!["campaigns", "unlink-lead"], "campaigns.unlink_lead"),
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
async fn reads_call_their_tools() {
    let s = ToolServer::start().await;
    let rows = json!({"items": [{"key": "MC-1", "name": "Spring webinar", "status": "live",
        "owner": {"name": "Maya Example"}, "start": "2026-11-01", "end": null}],
        "next_cursor": "next-page"});
    s.result(&rows);
    let out = s
        .run(&[
            "campaigns",
            "list",
            "--status",
            "live,planned",
            "--mine",
            "--q",
            "web",
            "--limit",
            "5",
            "--cursor",
            "c1",
        ])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), rows);
    s.assert_call(
        0,
        "campaigns_list",
        &json!({"status": ["live", "planned"], "mine": true, "q": "web", "limit": 5, "cursor": "c1"}),
    );
    s.result(&rows);
    let out = s.run(&["campaigns", "list", "--format", "table"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("Maya Example") && !out.stdout.contains("019aa000"));
    s.assert_call(1, "campaigns_list", &json!({}));

    for (index, (command, tool, args)) in [
        (
            vec!["campaigns", "get", "MC-1"],
            "campaigns_get",
            json!({"key": "MC-1"}),
        ),
        (
            vec!["campaigns", "performance", "MC-1"],
            "campaigns_performance",
            json!({"key": "MC-1"}),
        ),
        (
            vec![
                "campaigns",
                "leads",
                "MC-1",
                "--basis",
                "touch",
                "--include-retracted",
                "--limit",
                "7",
            ],
            "campaigns_leads",
            json!({"key": "MC-1", "basis": "touch", "include_retracted": true, "limit": 7}),
        ),
        (
            vec!["campaigns", "spend", "MC-1", "--cursor", "c2"],
            "campaigns_spend",
            json!({"key": "MC-1", "cursor": "c2"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let result = json!({"key": "MC-1", "truncated": false});
        s.result(&result);
        let out = s.run(&command).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(out.json(), result);
        s.assert_call(index + 2, tool, &args);
    }
}

fn applied() -> Value {
    json!({"status": "applied", "ref": "MC-1", "version": 2})
}

#[tokio::test]
async fn writes_call_their_tools_with_a_key() {
    let s = ToolServer::start().await;
    let cases: Vec<(Vec<&str>, &str, Value)> = vec![
        (
            vec![
                "campaigns",
                "create",
                "Spring webinar",
                "--type",
                "webinar",
                "--channel",
                "email",
                "--channel",
                "social",
                "--visibility",
                "org",
                "--idempotency-key",
                "k",
            ],
            "campaigns_create",
            json!({"name": "Spring webinar", "type": "webinar", "channels": ["email", "social"], "visibility": "org", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "update",
                "MC-1",
                "--version",
                "2",
                "--audience",
                "Founders",
                "--reason",
                "sharper",
                "--idempotency-key",
                "k",
            ],
            "campaigns_update",
            json!({"key": "MC-1", "version": 2, "audience": "Founders", "reason": "sharper", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "launch",
                "MC-1",
                "--version",
                "3",
                "--idempotency-key",
                "k",
            ],
            "campaigns_launch",
            json!({"key": "MC-1", "version": 3, "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "stop",
                "MC-1",
                "--version",
                "3",
                "--stop-reason",
                "budget",
                "--open-tasks",
                "cancel",
                "--note",
                "cut",
                "--idempotency-key",
                "k",
            ],
            "campaigns_stop",
            json!({"key": "MC-1", "version": 3, "stop_reason": "budget", "open_tasks": "cancel", "note": "cut", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "add-task",
                "MC-1",
                "--title",
                "Write copy",
                "--due",
                "2026-11-10",
                "--mode",
                "suggest",
                "--idempotency-key",
                "k",
            ],
            "campaigns_add_task",
            json!({"key": "MC-1", "tasks": [{"title": "Write copy", "due_date": "2026-11-10", "mode": "suggest"}], "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "create-link",
                "MC-1",
                "--url",
                "https://kestrel.example/x",
                "--utm-source",
                "newsletter",
                "--utm-medium",
                "email",
                "--code",
                "spring",
                "--idempotency-key",
                "k",
            ],
            "campaigns_create_link",
            json!({"key": "MC-1", "links": [{"destination_url": "https://kestrel.example/x", "utm_source": "newsletter", "utm_medium": "email", "code": "spring"}], "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "record-readout",
                "MC-1",
                "--window",
                "launch_30",
                "--text",
                "Signups doubled.",
                "--idempotency-key",
                "k",
            ],
            "campaigns_record_readout",
            json!({"key": "MC-1", "window": "launch_30", "text": "Signups doubled.", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "record-spend",
                "MC-1",
                "--date",
                "2026-11-01",
                "--amount-minor",
                "5000",
                "--currency",
                "USD",
                "--channel",
                "ads",
                "--idempotency-key",
                "k",
            ],
            "campaigns_record_spend",
            json!({"key": "MC-1", "date": "2026-11-01", "amount": {"amount_minor": 5000, "currency": "USD"}, "channel": "ads", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "link-lead",
                "MC-1",
                "--person",
                "P-12",
                "--company",
                "C-3",
                "--evidence-text",
                "Replied to the email",
                "--idempotency-key",
                "k",
            ],
            "campaigns_link_lead",
            json!({"key": "MC-1", "person_key": "P-12", "company_key": "C-3", "evidence_text": "Replied to the email", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "unlink-lead",
                "MC-1",
                "--person",
                "P-12",
                "--retract-reason",
                "wrong person",
                "--idempotency-key",
                "k",
            ],
            "campaigns_unlink_lead",
            json!({"key": "MC-1", "person_key": "P-12", "retract_reason": "wrong person", "idempotency_key": "k"}),
        ),
    ];
    for (index, (command, tool, args)) in cases.iter().enumerate() {
        s.result(&applied());
        let out = s.run(command).await;
        assert_eq!(out.code, 0, "{command:?}: {out:?}");
        s.assert_call(index, tool, args);
    }
}

#[tokio::test]
async fn a_missing_key_is_generated_and_files_feed_plans_and_batches() {
    let s = ToolServer::start().await;
    s.result(&applied());
    let out = s
        .run(&["campaigns", "launch", "MC-1", "--version", "3"])
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    let seen = s.seen();
    assert_uuid_v7(&seen[0].body["params"]["arguments"]["idempotency_key"]);

    let plan = json!({"name": "Autumn pilot", "goal": {"metric_key": "signups"}, "tasks": [{"title": "Brief"}]});
    s.result(&json!({"status": "proposed", "proposal": "PC-5"}));
    let out = s
        .input(
            &[
                "campaigns",
                "create",
                "--plan-file",
                "-",
                "--idempotency-key",
                "k",
            ],
            &plan.to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "campaigns_create",
        &json!({"plan": plan, "idempotency_key": "k"}),
    );

    let tasks = json!([{"title": "A"}, {"title": "B", "mode": "suggest"}]);
    s.result(&applied());
    let out = s
        .input(
            &[
                "campaigns",
                "add-task",
                "MC-1",
                "--file",
                "-",
                "--idempotency-key",
                "k",
            ],
            &tasks.to_string(),
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        2,
        "campaigns_add_task",
        &json!({"key": "MC-1", "tasks": tasks, "idempotency_key": "k"}),
    );

    let out = s
        .input(
            &["campaigns", "add-task", "MC-1", "--file", "-"],
            "{\"not\": \"an array\"}",
        )
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), 3);
}

const PARTNER: &str = "019aa000-0000-7000-8000-000000000001";
const FEEDBACK: &str = "019aa000-0000-7000-8000-000000000002";

#[test]
fn partner_commands_parse_and_refuse_incomplete_input() {
    for args in [
        vec!["campaigns", "partners", "MC-1"],
        vec![
            "campaigns",
            "partners",
            "MC-1",
            "--stage",
            "replied",
            "--limit",
            "5",
            "--cursor",
            "c",
        ],
        vec![
            "campaigns",
            "upsert-partner",
            "MC-1",
            "--person",
            "P-4",
            "--outlet",
            "Dev Weekly",
        ],
        vec![
            "campaigns",
            "upsert-partner",
            "MC-1",
            "--new-person-name",
            "Ada Example",
            "--new-person-email",
            "ada@kestrel.example",
        ],
        vec![
            "campaigns",
            "upsert-partner",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--version",
            "2",
            "--stage",
            "contacted",
        ],
        vec![
            "campaigns",
            "log-feedback",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--quote",
            "Too slow",
        ],
        vec![
            "campaigns",
            "log-feedback",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--feedback-id",
            FEEDBACK,
            "--route",
            "task",
        ],
        vec![
            "campaigns",
            "propose-access",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--version",
            "2",
            "--kind",
            "trial",
            "--granted-at",
            "2026-11-03",
        ],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec!["campaigns", "partners"],
        vec!["campaigns", "partners", "MC-1", "--stage", "bogus"],
        vec!["campaigns", "upsert-partner", "MC-1"],
        vec![
            "campaigns",
            "upsert-partner",
            "MC-1",
            "--person",
            "P-4",
            "--new-person-name",
            "A",
        ],
        vec!["campaigns", "upsert-partner", "MC-1", "--person", "4"],
        vec![
            "campaigns",
            "upsert-partner",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--stage",
            "replied",
        ],
        vec!["campaigns", "log-feedback", "MC-1", "--quote", "x"],
        vec!["campaigns", "log-feedback", "MC-1", "--partner-id", PARTNER],
        vec![
            "campaigns",
            "log-feedback",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--feedback-id",
            FEEDBACK,
        ],
        vec![
            "campaigns",
            "log-feedback",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--quote",
            "x",
            "--route",
            "task",
        ],
        vec![
            "campaigns",
            "log-feedback",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--feedback-id",
            FEEDBACK,
            "--route",
            "email",
        ],
        vec![
            "campaigns",
            "propose-access",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--version",
            "2",
            "--kind",
            "trial",
        ],
        vec![
            "campaigns",
            "propose-access",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--kind",
            "trial",
            "--granted-at",
            "2026-11-03",
        ],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn log_feedback_title_is_for_the_task_route_only() {
    let s = ToolServer::start().await;
    let args = |route: &'static str, title: bool| {
        let mut a = vec![
            "campaigns",
            "log-feedback",
            "MC-1",
            "--partner-id",
            PARTNER,
            "--feedback-id",
            FEEDBACK,
            "--route",
            route,
            "--idempotency-key",
            "k",
        ];
        if title {
            a.extend(["--title", "Speed"]);
        }
        a
    };
    let out = s.run(&args("product", true)).await;
    assert_ne!(out.code, 0, "{out:?}");
    assert!(s.seen().is_empty(), "nothing is sent");
}

#[tokio::test]
async fn partner_commands_call_their_tools() {
    let s = ToolServer::start().await;
    let cases: Vec<(Vec<&str>, &str, Value)> = vec![
        (
            vec![
                "campaigns",
                "partners",
                "MC-1",
                "--stage",
                "replied",
                "--limit",
                "5",
                "--cursor",
                "c1",
            ],
            "campaigns_partners",
            json!({"key": "MC-1", "stage": "replied", "limit": 5, "cursor": "c1"}),
        ),
        (
            vec![
                "campaigns",
                "upsert-partner",
                "MC-1",
                "--person",
                "P-4",
                "--outlet",
                "Dev Weekly",
                "--outlet-url",
                "https://devweekly.example",
                "--company",
                "C-3",
                "--notes",
                "n",
                "--stage",
                "researching",
                "--idempotency-key",
                "k",
                "--reason",
                "found",
            ],
            "campaigns_upsert_partner",
            json!({"key": "MC-1", "person_key": "P-4", "outlet": "Dev Weekly", "outlet_url": "https://devweekly.example",
                "company_key": "C-3", "notes": "n", "stage": "researching", "idempotency_key": "k", "reason": "found"}),
        ),
        (
            vec![
                "campaigns",
                "upsert-partner",
                "MC-1",
                "--new-person-name",
                "Ada Example",
                "--new-person-email",
                "ada@kestrel.example",
                "--idempotency-key",
                "k",
            ],
            "campaigns_upsert_partner",
            json!({"key": "MC-1", "new_person": {"full_name": "Ada Example", "email": "ada@kestrel.example"}, "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "upsert-partner",
                "MC-1",
                "--partner-id",
                PARTNER,
                "--version",
                "2",
                "--stage",
                "contacted",
                "--stage-note",
                "sent",
                "--idempotency-key",
                "k",
            ],
            "campaigns_upsert_partner",
            json!({"key": "MC-1", "partner_id": PARTNER, "version": 2, "stage": "contacted", "stage_note": "sent", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "log-feedback",
                "MC-1",
                "--partner-id",
                PARTNER,
                "--quote",
                "Too slow",
                "--source",
                "email",
                "--idempotency-key",
                "k",
            ],
            "campaigns_log_feedback",
            json!({"key": "MC-1", "partner_id": PARTNER, "quote": "Too slow", "source": "email", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "log-feedback",
                "MC-1",
                "--partner-id",
                PARTNER,
                "--feedback-id",
                FEEDBACK,
                "--route",
                "task",
                "--title",
                "Speed",
                "--idempotency-key",
                "k",
            ],
            "campaigns_log_feedback",
            json!({"key": "MC-1", "partner_id": PARTNER, "feedback_id": FEEDBACK, "route": "task", "title": "Speed", "idempotency_key": "k"}),
        ),
        (
            vec![
                "campaigns",
                "propose-access",
                "MC-1",
                "--partner-id",
                PARTNER,
                "--version",
                "2",
                "--kind",
                "trial",
                "--length-days",
                "30",
                "--workspace",
                "kestrel-demo",
                "--note",
                "review copy",
                "--granted-at",
                "2026-11-03",
                "--expires-at",
                "2026-12-03",
                "--idempotency-key",
                "k",
                "--reason",
                "agreed by mail",
            ],
            "campaigns_propose_access",
            json!({"key": "MC-1", "partner_id": PARTNER, "version": 2,
                "access": {"kind": "trial", "length_days": 30, "workspace": "kestrel-demo", "note": "review copy",
                    "granted_at": "2026-11-03", "expires_at": "2026-12-03"},
                "idempotency_key": "k", "reason": "agreed by mail"}),
        ),
        (
            vec![
                "campaigns",
                "add-task",
                "MC-1",
                "--title",
                "Follow up",
                "--mode",
                "suggest",
                "--description",
                "Hi Ada, a quick check-in.",
                "--idempotency-key",
                "k",
            ],
            "campaigns_add_task",
            json!({"key": "MC-1", "tasks": [{"title": "Follow up", "mode": "suggest", "description": "Hi Ada, a quick check-in."}], "idempotency_key": "k"}),
        ),
    ];
    for (index, (command, tool, args)) in cases.iter().enumerate() {
        s.result(&applied());
        let out = s.run(command).await;
        assert_eq!(out.code, 0, "{command:?}: {out:?}");
        s.assert_call(index, tool, args);
    }
}

#[tokio::test]
async fn partner_help_names_each_tool() {
    let s = ToolServer::start().await;
    for (command, needle) in [
        ("partners", "campaigns.partners"),
        ("upsert-partner", "campaigns.upsert_partner"),
        ("log-feedback", "campaigns.log_feedback"),
        ("propose-access", "campaigns.propose_access"),
    ] {
        let out = s.run(&["campaigns", command, "--help"]).await;
        assert_eq!(out.code, 0, "{out:?}");
        assert!(out.stdout.contains(needle), "{command}: {out:?}");
    }
}

#[test]
fn import_attendees_parses_and_refuses_incomplete_input() {
    for args in [
        vec![
            "campaigns",
            "import-attendees",
            "MC-1",
            "--file",
            "a.csv",
            "--source-label",
            "Summit",
        ],
        vec![
            "campaigns",
            "import-attendees",
            "MC-1",
            "--file",
            "-",
            "--source-label",
            "Summit",
            "--url",
            "https://events.example/summit",
            "--dry-run",
            "--idempotency-key",
            "k",
            "--reason",
            "r",
        ],
    ] {
        assert!(parses(&args), "{args:?}");
    }
    for args in [
        vec![
            "campaigns",
            "import-attendees",
            "MC-1",
            "--source-label",
            "S",
        ],
        vec!["campaigns", "import-attendees", "MC-1", "--file", "a.csv"],
        vec![
            "campaigns",
            "import-attendees",
            "--file",
            "a.csv",
            "--source-label",
            "S",
        ],
    ] {
        assert!(!parses(&args), "{args:?}");
    }
}

#[tokio::test]
async fn import_attendees_sends_the_csv_text_and_its_help_names_the_tool() {
    let s = ToolServer::start().await;
    let out = s.run(&["campaigns", "import-attendees", "--help"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.contains("campaigns.import_attendees"), "{out:?}");
    let csv = "name,email\nJane Fictional,jane@orchard.example\n";
    s.result(&applied());
    let out = s
        .input(
            &[
                "campaigns",
                "import-attendees",
                "MC-1",
                "--file",
                "-",
                "--source-label",
                "Autumn summit",
                "--url",
                "https://events.example/summit",
                "--dry-run",
                "--idempotency-key",
                "k",
            ],
            csv,
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        0,
        "campaigns_import_attendees",
        &json!({"key": "MC-1", "csv": csv, "source_label": "Autumn summit",
            "url": "https://events.example/summit", "dry_run": true, "idempotency_key": "k"}),
    );
    // Without --dry-run the member is left out; a missing file is a usage error.
    s.result(&applied());
    let out = s
        .input(
            &[
                "campaigns",
                "import-attendees",
                "MC-1",
                "--file",
                "-",
                "--source-label",
                "S",
                "--idempotency-key",
                "k2",
            ],
            csv,
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    s.assert_call(
        1,
        "campaigns_import_attendees",
        &json!({"key": "MC-1", "csv": csv, "source_label": "S", "idempotency_key": "k2"}),
    );
    let out = s
        .run(&[
            "campaigns",
            "import-attendees",
            "MC-1",
            "--file",
            "/nonexistent/none.csv",
            "--source-label",
            "S",
        ])
        .await;
    assert_eq!(out.code, 2, "{out:?}");
    assert_eq!(s.seen().len(), 2);
}
