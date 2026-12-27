//! The CRM's scheduled jobs (CC4 E3, D8, D15, D19) on a manual clock: hygiene, reconcile and
//! housekeeping, and the no-op-while-off rule.

use std::sync::Arc;

use serde_json::json;
use sqlx::Row;

use crate::support::{Fx, Script, cmd, member, user};

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

async fn deal(fx: &Fx, name: &str, owner: Option<u128>) {
    let mut body = json!({"name": name, "deal": {}});
    if let Some(owner) = owner {
        body["deal"] = json!({"owner_id": user(owner)});
    }
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap();
}

async fn missing(fx: &Fx) -> Vec<serde_json::Value> {
    fx.events("crm.deal.next_action_missing")
        .await
        .iter()
        .map(|r| r.get("payload"))
        .collect()
}

#[tokio::test]
async fn hygiene_raises_after_two_business_days_and_once_per_seven_days() {
    let fx = Fx::new().await;
    // A Friday morning: the clock for the deal's creation.
    at(&fx, "2026-10-23T09:00:00Z");
    deal(&fx, "Kestrel Robotics", None).await;
    for when in [
        "2026-10-23T12:00:00Z", // the same Friday
        "2026-10-26T07:00:00Z", // Monday: one business day
        "2026-10-27T07:00:00Z", // Tuesday before nine: still one and a bit
    ] {
        at(&fx, when);
        let report = fx.run_job("crm.hygiene").await;
        assert_eq!(report.by_kind.get("crm.hygiene"), Some(&1), "{report:?}");
        assert!(missing(&fx).await.is_empty(), "{when}");
    }
    // Tuesday 09:00: two business days have passed since Friday 09:00.
    at(&fx, "2026-10-27T09:00:00Z");
    fx.run_job("crm.hygiene").await;
    let raised = missing(&fx).await;
    assert_eq!(
        raised,
        [json!({"deal": "D-1", "company": "C-1", "since": "2026-10-23T09:00:00Z"})]
    );
    // Marker and event are one transaction.
    let marked: String = sqlx::query_scalar(
        "SELECT no_next_action_notified_at::text FROM crm.deal WHERE number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(marked.starts_with("2026-10-27 09:00:00"), "{marked}");
    // Not again for seven days, then again.
    for when in ["2026-10-27T12:00:00Z", "2026-11-02T10:00:00Z"] {
        at(&fx, when);
        fx.run_job("crm.hygiene").await;
        assert_eq!(missing(&fx).await.len(), 1, "{when}");
    }
    at(&fx, "2026-11-03T09:00:00Z");
    fx.run_job("crm.hygiene").await;
    assert_eq!(missing(&fx).await.len(), 2);
}

#[tokio::test]
async fn hygiene_skips_hidden_companies_closed_deals_and_marks_owners_in_the_facets() {
    let fx = Fx::new().await;
    at(&fx, "2026-10-19T09:00:00Z"); // a Monday
    deal(&fx, "Alpha Works", Some(2)).await; // D-1 owned
    deal(&fx, "Beta Works", None).await; // D-2 unowned: the lead gets it (the Inbox routes)
    deal(&fx, "Gamma Works", None).await; // D-3 hidden company
    deal(&fx, "Delta Works", None).await; // D-4 closed
    sqlx::query("UPDATE crm.company SET status = 'hidden' WHERE number = 3")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.service
        .close_deal(
            &fx.cx(member(1)),
            "D-4",
            cmd(json!({"outcome": "lost"})),
            None,
        )
        .await
        .unwrap();
    at(&fx, "2026-10-22T09:00:00Z");
    fx.run_job("crm.hygiene").await;
    let rows = fx.events("crm.deal.next_action_missing").await;
    let subjects: Vec<String> = rows.iter().map(|r| r.get("subject_ref")).collect();
    assert_eq!(subjects, ["D-1", "D-2"]);
    let owners: Vec<Option<String>> = rows
        .iter()
        .map(|r| {
            let facets: serde_json::Value = r.get("facets");
            facets["owner_id"].as_str().map(str::to_owned)
        })
        .collect();
    assert_eq!(owners, [Some(user(2).as_uuid().to_string()), None]);
}

#[tokio::test]
async fn every_job_is_a_no_op_while_the_module_is_off_and_catches_up_after() {
    let fx = Fx::new().await;
    at(&fx, "2026-10-19T09:00:00Z");
    deal(&fx, "Kestrel Robotics", None).await;
    at(&fx, "2026-10-22T09:00:00Z");
    fx.gate(false).await;
    for kind in ["crm.hygiene", "crm.reconcile", "crm.housekeeping"] {
        let report = fx.run_job(kind).await;
        assert_eq!(
            (report.by_kind.get(kind), report.retried, report.discarded),
            (Some(&1), 0, 0),
            "{kind}: {report:?}"
        );
    }
    assert!(missing(&fx).await.is_empty());
    let summaries: i64 = fx.scalar("SELECT count(*) FROM crm.company_summary").await;
    assert_eq!(summaries, 0, "reconcile did nothing");
    fx.gate(true).await;
    fx.run_job("crm.hygiene").await;
    assert_eq!(missing(&fx).await.len(), 1);
    fx.run_job("crm.reconcile").await;
    let summaries: i64 = fx.scalar("SELECT count(*) FROM crm.company_summary").await;
    assert_eq!(summaries, 1);
}

#[tokio::test]
async fn reconcile_repairs_the_mirror_and_the_summary_changed_behind_the_consumer() {
    let script = Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    deal(&fx, "Kestrel Robotics", None).await;
    let cx = fx.cx(member(1));
    fx.service
        .set_next_action(
            &cx,
            "D-1",
            cmd(json!({"kind": "follow_up", "due": "2026-11-03", "request_id": "r1"})),
        )
        .await
        .unwrap();
    let shown = || async {
        fx.scalar::<Option<String>>("SELECT next_action_key FROM crm.deal WHERE number = 1")
            .await
    };
    assert_eq!(shown().await.as_deref(), Some("T-1"));
    // The mirror is wiped and the summary is wrong, with no consumer to notice.
    sqlx::query("UPDATE crm.deal SET next_action_task_id = NULL, next_action_kind = NULL, next_action_due = NULL, next_action_key = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO crm.company_summary (company_id, last_activity_at, refreshed_at) SELECT id, '2000-01-01T00:00:00Z', now() FROM crm.company ON CONFLICT (company_id) DO UPDATE SET last_activity_at = EXCLUDED.last_activity_at")
        .execute(fx.test.admin())
        .await
        .unwrap();
    for (n, kind, when) in [
        (1, "crm.created", "2026-10-01T10:00:00Z"),
        (2, "meeting.held", "2026-10-10T10:00:00Z"),
        (3, "meeting.scheduled", "2026-12-01T10:00:00Z"),
    ] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, \
             visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) \
             SELECT gen_random_uuid(), c.id, $1::timestamptz, $2, 'crm', 'C-1', c.id, $3, '{}', now() \
             FROM crm.company c",
        )
        .bind(when)
        .bind(kind)
        .bind(format!("k{n}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    at(&fx, "2026-10-26T02:30:00Z");
    fx.run_job("crm.reconcile").await;
    assert_eq!(shown().await.as_deref(), Some("T-1"));
    let s = sqlx::query("SELECT last_activity_at::text AS a, last_meeting_at::text AS m, next_meeting_at::text AS n FROM crm.company_summary")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(s.get::<String, _>("a").starts_with("2026-10-10"));
    assert!(s.get::<String, _>("m").starts_with("2026-10-10"));
    assert!(s.get::<String, _>("n").starts_with("2026-12-01"));
    // A task Tasks no longer knows closes its row and clears the mirror.
    script.tasks.lock().unwrap().clear();
    fx.run_job("crm.reconcile").await;
    assert_eq!(shown().await, None);
    let rows: i64 = fx.scalar("SELECT count(*) FROM crm.linked_task").await;
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn housekeeping_purges_after_thirty_days_and_not_before() {
    let fx = Fx::new().await;
    at(&fx, "2026-10-01T09:00:00Z");
    deal(&fx, "Kestrel Robotics", None).await;
    deal(&fx, "Tessellate AI", None).await;
    fx.service
        .delete_company(&fx.cx(member(1)), "C-1", None)
        .await
        .unwrap();
    for (age, created) in [(40, "2026-08-22T00:00:00Z"), (5, "2026-10-20T00:00:00Z")] {
        sqlx::query("INSERT INTO crm.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) VALUES ('u', $1, 'crm.test', 'h', '{}', $2::timestamptz)")
            .bind(format!("k{age}"))
            .bind(created)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    at(&fx, "2026-10-30T09:00:00Z"); // 29 days
    fx.run_job("crm.housekeeping").await;
    fx.sweep_trash(wrapt_privacy_api::LegalHolds::empty()).await;
    assert_eq!(fx.count("company").await, 2);
    assert_eq!(fx.count("deal").await, 2);
    let requests: i64 = fx.scalar("SELECT count(*) FROM crm.tool_request").await;
    assert_eq!(requests, 1, "only the 40-day-old request goes");
    at(&fx, "2026-11-01T09:00:00Z"); // 31 days
    fx.run_job("crm.housekeeping").await;
    fx.sweep_trash(wrapt_privacy_api::LegalHolds::empty()).await;
    assert_eq!(fx.count("company").await, 1);
    assert_eq!(fx.count("deal").await, 1);
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM graph.entity WHERE (prefix = 'C' OR prefix = 'D') AND number = 1 ORDER BY prefix",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(states, ["purged", "purged"]);
    // The live company is untouched.
    assert!(fx.service.company(&fx.cx(member(1)), "C-2").await.is_ok());
}

#[tokio::test]
async fn the_registered_schedules_are_the_planned_ones() {
    let schedules = [
        wrapt_crm::hygiene_schedule(),
        wrapt_crm::reconcile_schedule(),
        wrapt_crm::housekeeping_schedule(),
    ];
    let got: Vec<(&str, &str, &str)> = schedules
        .iter()
        .map(|s| (s.name, s.cron, s.timezone))
        .collect();
    assert_eq!(
        got,
        [
            ("crm.hygiene", "0 7 * * 1-5", "UTC"),
            ("crm.reconcile", "30 2 * * *", "UTC"),
            ("crm.housekeeping", "30 3 * * *", "UTC"),
        ]
    );
}
