//! The event attendee import (CM7a group C): matching by exact email through the CRM port, the
//! `event_import` basis and its deduplication, retractions that stay, erased people, dry runs,
//! the agent ceiling, the data class and the rule that no email is stored.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns_api::{
    CampaignAttendeeImport, CampaignAttendeeInvalidReason, CampaignImportAttendees, CampaignsError,
};
use wrapt_core::actor::AgentKind;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::{Actor, Ctx};

use crate::support::{Fx, agent, cmd, member};

fn pii(p: wrapt_core::principal::Principal) -> wrapt_core::principal::Principal {
    p.with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]))
}

fn import(csv: &str) -> CampaignImportAttendees {
    cmd(
        json!({"csv": csv, "source_label": "Autumn summit", "url": "https://events.example/summit"}),
    )
}

fn dry(csv: &str) -> CampaignImportAttendees {
    cmd(json!({"csv": csv, "source_label": "Autumn summit", "dry_run": true}))
}

async fn run(fx: &Fx, key: &str, csv: &str) -> CampaignAttendeeImport {
    let cx = fx.cx(pii(member(1)));
    fx.service
        .import_attendees(&cx, key, import(csv))
        .await
        .unwrap()
}

fn number(key: &str) -> i64 {
    key.trim_start_matches("MC-").parse().unwrap()
}

async fn rows(fx: &Fx, key: &str) -> Vec<(String, String, bool)> {
    sqlx::query_as(
        "SELECT l.person_key, l.basis, l.retracted_at IS NOT NULL FROM campaigns.lead_link l \
         JOIN campaigns.campaign c ON c.id = l.campaign_id WHERE c.number = $1 \
         ORDER BY l.person_key, l.basis, l.created_at",
    )
    .bind(number(key))
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn insert_link(fx: &Fx, key: &str, person: &str, basis: &str, retracted: bool) {
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, evidence, created_at, retracted_at) \
         SELECT $1, c.id, $3, $4, '{}', now(), CASE WHEN $5 THEN now() END FROM campaigns.campaign c WHERE c.number = $2",
    )
    .bind(Uuid::now_v7())
    .bind(number(key))
    .bind(person)
    .bind(basis)
    .bind(retracted)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn directory(fx: &Fx) {
    fx.emails
        .add("jane.rowan@orchard.example", "P-1", "Jane Rowan");
    fx.emails.add("sam.lee@harbor.example", "P-2", "Sam Lee");
    fx.keys.person("P-1");
    fx.keys.person("P-2");
}

const CSV: &str = "Name,Email,Company\nJane Rowan,Jane.Rowan@Orchard.example,Orchard\nSam Lee,sam.lee@harbor.example,Harbor\nNo One,no.one@nowhere.example,X\n";

#[tokio::test]
async fn matched_people_are_linked_with_evidence_and_unmatched_are_only_returned() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;

    let r = run(&fx, &c.key, CSV).await;
    assert!(!r.dry_run);
    assert_eq!(r.rows, 3);
    assert_eq!(
        r.linked
            .iter()
            .map(|p| (p.row, p.person_key.as_str(), p.name.as_str()))
            .collect::<Vec<_>>(),
        [(2, "P-1", "Jane Rowan"), (3, "P-2", "Sam Lee")]
    );
    assert_eq!(r.suggested.len(), 1);
    assert_eq!(
        (
            r.suggested[0].row,
            r.suggested[0].email.as_str(),
            r.suggested[0].name.as_deref()
        ),
        (4, "no.one@nowhere.example", Some("No One"))
    );
    assert!(r.already_linked.is_empty() && r.retracted.is_empty() && r.invalid.is_empty());
    assert_eq!(r.erased, 0);

    let stored: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT person_key, evidence FROM campaigns.lead_link WHERE basis = 'event_import' ORDER BY person_key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].1["text"], "Attendee of Autumn summit");
    assert_eq!(stored[0].1["url"], "https://events.example/summit");
    // The ordinary lead event per link, and one activity entry (an updated event) with counts.
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 2);
    let payload: serde_json::Value = fx.events("campaigns.lead.linked").await[0].get("payload");
    assert_eq!(payload["basis"], "event_import");
    let updated: Vec<serde_json::Value> = fx
        .events("campaigns.campaign.updated")
        .await
        .iter()
        .map(|r| r.get("payload"))
        .filter(|p: &serde_json::Value| p["changes"].get("attendee_import").is_some())
        .collect();
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0]["changes"]["attendee_import"]["to"]["linked"], 2);

    // A second import changes nothing and says so.
    let again = run(&fx, &c.key, CSV).await;
    assert!(again.linked.is_empty());
    assert_eq!(again.already_linked.len(), 2);
    assert_eq!(again.suggested.len(), 1);
    assert_eq!(rows(&fx, &c.key).await.len(), 2);
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 2);
}

#[tokio::test]
async fn no_campaigns_table_stores_an_unmatched_email_or_name() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    run(&fx, &c.key, CSV).await;
    let dry_run = fx
        .service
        .import_attendees(&fx.cx(pii(member(1))), &c.key, dry(CSV))
        .await
        .unwrap();
    assert!(dry_run.dry_run);

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'campaigns' AND table_type = 'BASE TABLE'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(tables.len() > 10, "{tables:?}");
    for t in tables {
        let hits: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM campaigns.{t} x WHERE to_jsonb(x)::text ILIKE '%nowhere.example%' \
             OR to_jsonb(x)::text ILIKE '%no.one%' OR to_jsonb(x)::text ILIKE '%orchard.example%' \
             OR to_jsonb(x)::text ILIKE '%harbor.example%'"
        )))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(hits, 0, "{t} stores an attendee email");
    }
    let in_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE payload::text ILIKE '%nowhere.example%' \
         OR payload::text ILIKE '%orchard.example%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(in_events, 0);
}

#[tokio::test]
async fn only_the_event_import_basis_is_deduplicated() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    insert_link(&fx, &c.key, "P-1", "touch", false).await;
    insert_link(&fx, &c.key, "P-2", "manual", false).await;

    let r = run(&fx, &c.key, CSV).await;
    assert_eq!(r.linked.len(), 2, "{r:?}");
    assert!(r.already_linked.is_empty());
    assert_eq!(
        rows(&fx, &c.key).await,
        [
            ("P-1".into(), "event_import".into(), false),
            ("P-1".into(), "touch".into(), false),
            ("P-2".into(), "event_import".into(), false),
            ("P-2".into(), "manual".into(), false),
        ]
    );
}

#[tokio::test]
async fn a_retracted_import_link_stays_retracted_and_is_reported() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    insert_link(&fx, &c.key, "P-1", "event_import", true).await;

    let r = run(&fx, &c.key, CSV).await;
    assert_eq!(r.retracted.len(), 1);
    assert_eq!(
        (r.retracted[0].row, r.retracted[0].person_key.as_str()),
        (2, "P-1")
    );
    assert_eq!(r.linked.len(), 1);
    assert_eq!(
        rows(&fx, &c.key).await,
        [
            ("P-1".into(), "event_import".into(), true),
            ("P-2".into(), "event_import".into(), false),
        ]
    );
    // A retraction of another basis does not block the import.
    let d = fx.live(&member(1), "Second summit").await;
    insert_link(&fx, &d.key, "P-1", "touch", true).await;
    let r = run(&fx, &d.key, CSV).await;
    assert_eq!(r.linked.len(), 2);
    assert!(r.retracted.is_empty());
}

#[tokio::test]
async fn an_erased_person_counts_and_gets_no_link() {
    let fx = Fx::new().await;
    directory(&fx);
    fx.erasure.erase("P-2");
    let c = fx.live(&member(1), "Summit").await;
    let r = run(&fx, &c.key, CSV).await;
    assert_eq!(r.erased, 1);
    assert_eq!(r.linked.len(), 1);
    assert_eq!(
        rows(&fx, &c.key).await,
        [("P-1".into(), "event_import".into(), false)]
    );
    // The local tombstone counts too.
    sqlx::query(
        "INSERT INTO campaigns.erased_person (person_key, erased_at) VALUES ('P-1', now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let d = fx.live(&member(1), "Another").await;
    let r = run(&fx, &d.key, CSV).await;
    assert_eq!((r.erased, r.linked.len()), (2, 0));
}

#[tokio::test]
async fn a_dry_run_reports_and_writes_nothing() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    let updated_before = fx.event_count("campaigns.campaign.updated").await;
    let r = fx
        .service
        .import_attendees(&fx.cx(pii(member(1))), &c.key, dry(CSV))
        .await
        .unwrap();
    assert!(r.dry_run);
    assert_eq!((r.linked.len(), r.suggested.len()), (2, 1));
    assert!(rows(&fx, &c.key).await.is_empty());
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 0);
    assert_eq!(
        fx.event_count("campaigns.campaign.updated").await,
        updated_before
    );
}

#[tokio::test]
async fn invalid_rows_and_files_are_reported() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    let csv = "email,name\n,Nobody\nnot-an-email,Bad\njane.rowan@orchard.example,Jane\nJANE.ROWAN@orchard.example,Jane again\n";
    let r = run(&fx, &c.key, csv).await;
    assert_eq!(r.rows, 4);
    assert_eq!(
        r.invalid
            .iter()
            .map(|i| (i.row, i.reason))
            .collect::<Vec<_>>(),
        [
            (2, CampaignAttendeeInvalidReason::MissingEmail),
            (3, CampaignAttendeeInvalidReason::BadEmail),
            (5, CampaignAttendeeInvalidReason::DuplicateInFile),
        ]
    );
    assert_eq!(r.linked.len(), 1);

    let cx = fx.cx(pii(member(1)));
    for bad in [
        import("name\nJane\n"),
        import(""),
        cmd(json!({"csv": "email\na@b.example\n", "source_label": "  "})),
        cmd(json!({"csv": "email\na@b.example\n", "source_label": "x", "url": "ftp://x"})),
    ] {
        assert!(matches!(
            fx.service
                .import_attendees(&cx, &c.key, bad)
                .await
                .unwrap_err(),
            CampaignsError::Invalid(_)
        ));
    }
    let many: String = std::iter::once("email\n".to_owned())
        .chain((0..2001).map(|i| format!("a{i}@x.example\n")))
        .collect();
    assert!(matches!(
        fx.service
            .import_attendees(&cx, &c.key, import(&many))
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
}

#[tokio::test]
async fn the_import_needs_the_data_class_write_access_and_an_open_campaign() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    // No dc:crm.pii.
    assert_eq!(
        fx.service
            .import_attendees(&fx.cx(member(1)), &c.key, import(CSV))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    // A member who is not on the campaign can read it but not write it.
    assert_eq!(
        fx.service
            .import_attendees(&fx.cx(pii(member(2))), &c.key, import(CSV))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert!(rows(&fx, &c.key).await.is_empty());
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        fx.service
            .import_attendees(&fx.cx(pii(member(1))), &c.key, import(CSV))
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    assert_eq!(
        fx.service
            .import_attendees(&fx.cx(pii(member(1))), "MC-999", import(CSV))
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
}

fn agent_cx(fx: &Fx, direct: bool) -> Ctx {
    let (a, p): (Actor, _) = agent(1, AgentKind::Thread, direct);
    Ctx::builder(a, pii(p), fx.clock.clone()).build().unwrap()
}

fn csv_of(n: usize) -> String {
    std::iter::once("email,name\n".to_owned())
        .chain((0..n).map(|i| format!("guest{i}@event.example,Guest {i}\n")))
        .collect()
}

#[tokio::test]
async fn an_agent_may_import_20_rows_and_21_are_refused_before_any_effect() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;
    let cx = agent_cx(&fx, true);

    let mut twenty = csv_of(18);
    twenty.push_str("jane.rowan@orchard.example,Jane\nsam.lee@harbor.example,Sam\n");
    let r = fx
        .service
        .import_attendees(&cx, &c.key, import(&twenty))
        .await
        .unwrap();
    assert_eq!((r.rows, r.linked.len(), r.suggested.len()), (20, 2, 18));
    assert_eq!(rows(&fx, &c.key).await.len(), 2);

    let d = fx.live(&member(1), "Second").await;
    let before = fx.event_count("campaigns.lead.linked").await;
    let mut twenty_one = csv_of(19);
    twenty_one.push_str("jane.rowan@orchard.example,Jane\nsam.lee@harbor.example,Sam\n");
    assert_eq!(
        fx.service
            .import_attendees(&cx, &d.key, import(&twenty_one))
            .await
            .unwrap_err(),
        CampaignsError::AgentBatchTooLarge
    );
    assert!(rows(&fx, &d.key).await.is_empty());
    assert_eq!(fx.event_count("campaigns.lead.linked").await, before);
    // A person is not limited to 20.
    let r = run(&fx, &d.key, &twenty_one).await;
    assert_eq!(r.rows, 21);
    assert_eq!(r.linked.len(), 2);
    // An agent without a direct grant is refused, as for every direct write.
    assert_eq!(
        fx.service
            .import_attendees(&agent_cx(&fx, false), &c.key, import(CSV))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
}

#[tokio::test]
async fn the_http_route_is_a_post_custom_method_and_refuses_a_caller_without_the_data_class() {
    let api = crate::support::http::Api::new().await;
    directory(&api.fx);
    let c = api.fx.live(&member(1), "Http summit").await;
    let uri = format!("/api/v1/campaigns/{}/attendees:import", c.key);
    let r = api
        .send(
            "tok-ann",
            "POST",
            "/api/v1/campaigns/{key}/attendees:import",
            &uri,
            &[],
            Some(json!({"csv": CSV, "source_label": "Autumn summit"})),
        )
        .await;
    assert_eq!(r.status, 403, "{:?}", r.body);
    assert!(rows(&api.fx, &c.key).await.is_empty());
}

/// An erasure that commits while the import waits for the person lock must win. The
/// second transaction plays the erasure: it holds the person lock, the import starts and waits,
/// the tombstone is written and committed, the lock is released.
#[tokio::test]
async fn an_erasure_that_commits_while_the_import_waits_leaves_no_link() {
    let fx = Fx::new().await;
    directory(&fx);
    let c = fx.live(&member(1), "Summit").await;

    let mut erasure = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('campaigns.person:' || $1, 0))")
        .bind("P-1")
        .execute(&mut *erasure)
        .await
        .unwrap();

    let (service, key, cx) = (fx.service.clone(), c.key.clone(), fx.cx(pii(member(1))));
    let import = tokio::spawn(async move {
        service
            .import_attendees(&cx, &key, self::import(CSV))
            .await
            .unwrap()
    });
    // Let the import reach the lock (it has read no tombstone worth waiting for).
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!import.is_finished(), "the import should wait for the lock");

    sqlx::query(
        "INSERT INTO campaigns.erased_person (person_key, erased_at) VALUES ('P-1', now())",
    )
    .execute(&mut *erasure)
    .await
    .unwrap();
    erasure.commit().await.unwrap();

    let r = tokio::time::timeout(std::time::Duration::from_secs(20), import)
        .await
        .expect("the import finishes once the lock is free")
        .unwrap();
    assert_eq!(r.erased, 1);
    assert_eq!(
        rows(&fx, &c.key).await,
        [("P-2".into(), "event_import".into(), false)]
    );
}
