//! Events and activity (CC4 D1, D12): the catalog and its schemas, the describer, and the events
//! each write path emits in its own transaction with the version after the change, the entity's
//! ACL and the facets the plan names. Rows are read from the outbox the transaction wrote to,
//! the same table `assert_emitted!` inspects before commit.

use rstest::rstest;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_events::{Event, Events};

use crate::support::{Fx, cmd, member, pii_member, user};

const ACTIVITY: [&str; 13] = [
    "crm.company.created",
    "crm.company.updated",
    "crm.company.deleted",
    "crm.company.restored",
    "crm.company.merged",
    "crm.person.merged",
    "crm.person.created",
    "crm.person.updated",
    "crm.deal.created",
    "crm.deal.updated",
    "crm.signal.acknowledged",
    "crm.company_account.linked",
    "crm.company_account.unlinked",
];

const ALL: [&str; 26] = [
    "crm.company.created",
    "crm.company.updated",
    "crm.company.hidden",
    "crm.company.deleted",
    "crm.company.restored",
    "crm.company.domain_added",
    "crm.company.domain_removed",
    "crm.company.merged",
    "crm.person.merged",
    "crm.person.created",
    "crm.person.updated",
    "crm.deal.created",
    "crm.deal.updated",
    "crm.deal.stage_changed",
    "crm.deal.owner_changed",
    "crm.deal.closed",
    "crm.deal.reopened",
    "crm.deal.deleted",
    "crm.deal.restored",
    "crm.deal.next_action_changed",
    "crm.deal.next_action_missing",
    "crm.signal.fired",
    "crm.signal.acknowledged",
    "crm.person.touch_recorded",
    "crm.company_account.linked",
    "crm.company_account.unlinked",
];

fn org() -> Value {
    json!({"visibility": "org", "principals": [], "data_class": null})
}

/// The snapshot of an event about a row of the Default project (ADR-0112, PJ6 M5): rows are born
/// with their project and the snapshot carries it.
fn org_in_default() -> Value {
    json!({
        "visibility": "org", "principals": [], "data_class": null,
        "project_id": wrapt_projects_api::DEFAULT_PROJECT_ID,
    })
}

fn event(event_type: &str, subject: &str, payload: &Value) -> Event {
    serde_json::from_value(json!({
        "id": "019a0000-0000-7000-8000-000000000002", "type": event_type, "schema_version": 1,
        "occurred_at": "2026-10-24T12:00:00Z",
        "actor": {"type": "system", "user_id": "00000000-0000-7000-8000-000000000001", "component": "crm.fixture"},
        "subject": {"ref": subject, "id": "019a0000-0000-7000-8000-000000000042", "version": 2},
        "payload": payload.clone(), "facets": null, "causation_id": null,
        "correlation_id": "019a0000-0000-7000-8000-000000000003", "client_key": null,
        "traceparent": null, "acl": org(), "feed_seq": 0
    }))
    .unwrap()
}

const COMPANY_ID: &str = "019a0000-0000-7000-8000-000000000099";

fn fixtures() -> Vec<(&'static str, &'static str, Value)> {
    let change = json!({"from": "a", "to": "b"});
    vec![
        (
            "crm.company.created",
            "C-1",
            json!({"number": 1, "name": "Kestrel Robotics", "status": "active", "owner_id": null, "website": null, "source": null, "origin": "manual", "relationship": null, "domains": ["kestrel-robotics.example"], "custom": {}}),
        ),
        (
            "crm.company.updated",
            "C-1",
            json!({"changes": {"source": change, "domains": change, "contacts": change}}),
        ),
        ("crm.company.hidden", "C-1", json!({})),
        ("crm.company.deleted", "C-1", json!({})),
        ("crm.company.restored", "C-1", json!({})),
        (
            "crm.company.domain_added",
            "C-1",
            json!({"domain": "kestrel-robotics.example", "primary": true}),
        ),
        (
            "crm.company.domain_removed",
            "C-1",
            json!({"domain": "kestrel-robotics.example"}),
        ),
        (
            "crm.person.created",
            "P-1",
            json!({"number": 1, "status": "active", "origin": "manual", "email_count": 2, "company": "C-1"}),
        ),
        (
            "crm.person.updated",
            "P-1",
            json!({"changes": {"name_changed": true, "emails": {"from_count": 1, "to_count": 2}, "phone_changed": false, "linkedin_changed": false, "custom_keys": []}}),
        ),
        (
            "crm.deal.created",
            "D-1",
            json!({"number": 1, "company": "C-1", "company_id": COMPANY_ID, "pipeline": "sales", "stage": "inbound", "stage_kind": "open", "status": "open", "rank": "a0", "stage_entered_at": "2026-10-24T12:00:00Z", "custom": {}}),
        ),
        (
            "crm.deal.updated",
            "D-1",
            json!({"company_id": COMPANY_ID, "changes": {"company_name": change}}),
        ),
        (
            "crm.deal.stage_changed",
            "D-1",
            json!({"from_stage": "inbound", "to_stage": "demo", "from_kind": "open", "to_kind": "open"}),
        ),
        (
            "crm.deal.owner_changed",
            "D-1",
            json!({"from": null, "to": "019a0000-0000-7000-8000-000000000011"}),
        ),
        (
            "crm.deal.closed",
            "D-1",
            json!({"outcome": "lost", "reason": "No budget", "previous_status": "open"}),
        ),
        (
            "crm.deal.reopened",
            "D-1",
            json!({"stage": "demo", "from_outcome": "lost"}),
        ),
        ("crm.deal.deleted", "D-1", json!({})),
        ("crm.deal.restored", "D-1", json!({})),
        (
            "crm.deal.next_action_changed",
            "D-1",
            json!({"deal": "D-1"}),
        ),
        (
            "crm.deal.next_action_missing",
            "D-1",
            json!({"deal": "D-1", "company": "C-1", "since": "2026-10-20T08:00:00Z"}),
        ),
        (
            "crm.signal.fired",
            "C-1",
            json!({"signal_id": "019a0000-0000-7000-8000-000000000050", "company": "C-1", "source": "web", "recipient": "019a0000-0000-7000-8000-000000000011", "rule": "web_buying_signal", "severity": "notify", "text": "Read /pricing 3\u{d7} this week"}),
        ),
        (
            "crm.signal.acknowledged",
            "C-1",
            json!({"signal_id": "019a0000-0000-7000-8000-000000000050", "company": "C-1"}),
        ),
        (
            "crm.company_account.linked",
            "C-1",
            json!({"company": "C-1", "account_ref": "quince:ws-1", "link_source": "manual"}),
        ),
        (
            "crm.company_account.unlinked",
            "C-1",
            json!({"company": "C-1", "account_ref": "quince:ws-1", "link_source": "manual"}),
        ),
        (
            "crm.person.touch_recorded",
            "P-1",
            json!({"person": "P-1", "person_id": "019a0000-0000-7000-8000-000000000060", "first_touch": {"channel": "Paid Search", "campaign": "spring", "at": "2026-10-01T08:00:00Z"}, "last_touch": null, "self_reported": "a podcast", "event_id": "019a0000-0000-7000-8000-000000000061"}),
        ),
    ]
}

#[test]
fn the_catalog_has_twenty_six_events_and_thirteen_activity_types_each_at_version_one() {
    let events = Events::builder()
        .module(wrapt_crm::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    assert_eq!(catalog.len(), ALL.len());
    for name in ALL {
        let info = catalog.iter().find(|i| i.event_type == name).unwrap();
        assert_eq!(info.module, "crm");
        assert_eq!(info.newest_version, 1, "{name}");
        assert_eq!(info.versions.len(), 1, "{name}");
        assert_eq!(info.activity, ACTIVITY.contains(&name), "{name}");
    }
}

#[rstest]
#[case(0)]
#[case(1)]
#[case(2)]
#[case(3)]
#[case(4)]
#[case(5)]
#[case(6)]
#[case(7)]
#[case(8)]
#[case(9)]
#[case(10)]
#[case(11)]
#[case(12)]
#[case(13)]
#[case(14)]
#[case(15)]
#[case(16)]
#[case(17)]
#[case(18)]
#[case(19)]
#[case(20)]
#[case(21)]
#[case(22)]
#[case(23)]
#[test]
fn every_fixture_validates_against_its_schema_and_activity_types_have_one_entry(
    #[case] index: usize,
) {
    let (name, subject, payload) = fixtures().remove(index);
    let module = wrapt_crm::module_events();
    let describer = module.describer.clone().unwrap();
    let events = Events::builder().module(module).build().unwrap();
    let info = events
        .catalog()
        .iter()
        .find(|i| i.event_type == name)
        .unwrap()
        .clone();
    let schema = info.versions[0].schema.clone().to_value();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(
        validator.is_valid(&payload),
        "{name}: {:?}",
        validator
            .iter_errors(&payload)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    let entries = describer.describe(&event(name, subject, &payload));
    if ACTIVITY.contains(&name) {
        assert_eq!(entries.len(), 1, "{name}");
        // Summaries name keys, never titles, and the data is the payload (the field diffs).
        assert!(
            entries[0].summary.contains(&format!("[[{subject}]]")),
            "{name}"
        );
        assert!(!entries[0].summary.contains("Kestrel"), "{name}");
        assert_eq!(entries[0].data, payload, "{name}");
        if name.starts_with("crm.deal.") {
            // A deal's activity also shows under its company.
            assert_eq!(
                entries[0].related_ids,
                [COMPANY_ID.parse::<Uuid>().unwrap()],
                "{name}"
            );
        } else {
            assert!(entries[0].related_ids.is_empty(), "{name}");
        }
    } else {
        assert!(entries.is_empty(), "{name}: consumer signals have no entry");
    }
}

#[test]
fn malformed_activity_payloads_produce_no_entry() {
    let d = wrapt_crm::module_events().describer.unwrap();
    for name in ACTIVITY
        .iter()
        .filter(|n| !n.ends_with(".deleted") && !n.ends_with(".restored"))
    {
        assert!(
            d.describe(&event(name, "C-1", &json!({"number": "x", "changes": 1})))
                .is_empty(),
            "{name}"
        );
    }
}

fn merged_payloads() -> (Value, Value) {
    let company = json!({
        "from": {"id": "019a0000-0000-7000-8000-0000000000a1", "ref": "C-12", "name": "Kestrel Robotics Ltd"},
        "into": {"id": "019a0000-0000-7000-8000-0000000000a2", "ref": "C-7", "name": "Kestrel Robotics"},
        "moved_deals": [{"id": "019a0000-0000-7000-8000-0000000000b1", "ref": "D-40"}],
        "merged_deals": [{
            "from": {"id": "019a0000-0000-7000-8000-0000000000b2", "ref": "D-41"},
            "into": {"id": "019a0000-0000-7000-8000-0000000000b3", "ref": "D-38"}
        }],
        "merge_record": "019a0000-0000-7000-8000-0000000000c1"
    });
    let person = json!({
        "from": {"id": "019a0000-0000-7000-8000-0000000000d1", "ref": "P-31"},
        "into": {"id": "019a0000-0000-7000-8000-0000000000d2", "ref": "P-9"},
        "merge_record": "019a0000-0000-7000-8000-0000000000c2"
    });
    (company, person)
}

#[rstest]
#[case(
    "crm.company.merged",
    "C-7",
    "Merged Kestrel Robotics Ltd ([[C-12]]) into this company"
)]
#[case("crm.person.merged", "P-9", "Merged [[P-31]] into this person")]
fn merge_events_validate_and_read_as_one_activity_entry(
    #[case] name: &str,
    #[case] subject: &str,
    #[case] summary: &str,
) {
    let (company, person) = merged_payloads();
    let payload = if name.contains("company") {
        company
    } else {
        person
    };
    let module = wrapt_crm::module_events();
    let describer = module.describer.clone().unwrap();
    let events = Events::builder().module(module).build().unwrap();
    let info = events
        .catalog()
        .iter()
        .find(|i| i.event_type == name)
        .unwrap()
        .clone();
    let validator = jsonschema::validator_for(&info.versions[0].schema.clone().to_value()).unwrap();
    assert!(validator.is_valid(&payload), "{name}");
    let entries = describer.describe(&event(name, subject, &payload));
    assert_eq!(entries.len(), 1, "{name}");
    assert_eq!(entries[0].summary, summary);
    assert_eq!(entries[0].data, payload);
    assert!(entries[0].related_ids.is_empty());
    // A person payload carries no name (ADR-0019).
    if name.contains("person") {
        assert!(!payload.to_string().contains("name"));
    }
    assert!(
        describer
            .describe(&event(name, subject, &json!({"from": 1})))
            .is_empty()
    );
}

struct Ev {
    subject: String,
    version: i64,
    acl: Value,
    facets: Value,
    payload: Value,
}

async fn rows(fx: &Fx, kind: &str) -> Vec<Ev> {
    fx.events(kind)
        .await
        .iter()
        .map(|r| Ev {
            subject: r.get("subject_ref"),
            version: r.get::<Option<i64>, _>("subject_version").unwrap(),
            acl: r.get("acl"),
            facets: r.get::<Option<Value>, _>("facets").unwrap_or(Value::Null),
            payload: r.get("payload"),
        })
        .collect()
}

async fn last(fx: &Fx, kind: &str) -> Ev {
    rows(fx, kind)
        .await
        .pop()
        .unwrap_or_else(|| panic!("no {kind}"))
}

#[tokio::test]
async fn every_write_path_emits_its_events_with_the_version_acl_and_facets() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    // Create company + deal in one transaction.
    let c = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                       "owner_id": user(1), "relationship": "partner", "deal": {"owner_id": user(2)},
                       "custom": {"seats": 14}})),
        )
        .await
        .unwrap();
    let e = last(&fx, "crm.company.created").await;
    assert_eq!((e.subject.as_str(), e.version), ("C-1", 1));
    assert_eq!(e.acl, org_in_default());
    assert_eq!(
        e.facets,
        json!({"status": "active", "owner_id": user(1), "relationship": "partner"})
    );
    assert_eq!(e.payload["domains"], json!(["kestrel-robotics.example"]));
    let d = last(&fx, "crm.deal.created").await;
    assert_eq!((d.subject.as_str(), d.version), ("D-1", 1));
    assert_eq!(d.acl, org_in_default());
    assert_eq!(
        d.facets,
        json!({"company_ref": "C-1", "company_status": "active", "pipeline": "sales",
               "stage": "inbound", "stage_kind": "open", "status": "open", "owner_id": user(2)})
    );
    assert_eq!(d.payload["company"], "C-1");

    // Update: the version after the change, the changed fields only.
    let c = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"source": "Conference"})),
            Some(c.version),
        )
        .await
        .unwrap();
    let e = last(&fx, "crm.company.updated").await;
    assert_eq!((e.subject.as_str(), e.version), ("C-1", c.version.get()));
    assert_eq!(
        e.payload["changes"],
        json!({"source": {"from": null, "to": "Conference"}})
    );
    // A rename updates the open deal and says so.
    let c = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"name": "Kestrel Robotics GmbH"})),
            None,
        )
        .await
        .unwrap();
    let e = last(&fx, "crm.company.updated").await;
    assert_eq!(e.version, c.version.get());
    let d = last(&fx, "crm.deal.updated").await;
    assert_eq!((d.subject.as_str(), d.version), ("D-1", 2));
    assert_eq!(
        d.payload["changes"]["company_name"],
        json!({"from": "Kestrel Robotics", "to": "Kestrel Robotics GmbH"})
    );
    // A seat count change moves no value (CP3c: the per-unit rate is gone), so the deal
    // emits nothing new.
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": 20}})), None)
        .await
        .unwrap();
    let d = last(&fx, "crm.deal.updated").await;
    assert_eq!(d.version, 2);
    // Hiding emits both the signal and the update.
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"status": "hidden"})), None)
        .await
        .unwrap();
    let h = last(&fx, "crm.company.hidden").await;
    assert_eq!(h.subject, "C-1");
    assert_eq!(h.facets["status"], "hidden");
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"status": "active"})), None)
        .await
        .unwrap();
    // Domains.
    let c = fx
        .service
        .add_domain(&cx, "C-1", cmd(json!({"domain": "kestrel.example"})), None)
        .await
        .unwrap();
    let a = last(&fx, "crm.company.domain_added").await;
    assert_eq!(
        a.payload,
        json!({"domain": "kestrel.example", "primary": false})
    );
    assert_eq!(a.version, c.version.get());
    let u = last(&fx, "crm.company.updated").await;
    assert_eq!(u.version, c.version.get());
    assert!(u.payload["changes"].get("domains").is_some());
    let c = fx
        .service
        .remove_domain(&cx, "C-1", "kestrel.example", None)
        .await
        .unwrap();
    let r = last(&fx, "crm.company.domain_removed").await;
    assert_eq!(r.payload, json!({"domain": "kestrel.example"}));
    assert_eq!(r.version, c.version.get());

    // Person and contacts: counts and keys only.
    let p = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}],
                       "phone": "+1 555 010 4242"})),
        )
        .await
        .unwrap();
    let e = last(&fx, "crm.person.created").await;
    assert_eq!((e.subject.as_str(), e.version), ("P-1", 1));
    assert_eq!(e.acl, org_in_default());
    assert_eq!(e.payload["email_count"], 1);
    let p = fx
        .service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({"full_name": "Jonas B. Example", "phone": "555 0101"})),
            Some(p.version),
        )
        .await
        .unwrap();
    let e = last(&fx, "crm.person.updated").await;
    assert_eq!(e.version, p.version.get());
    assert_eq!(e.payload["changes"]["name_changed"], true);
    assert_eq!(e.payload["changes"]["phone_changed"], true);
    let c = fx
        .service
        .add_contact(&cx, "C-1", cmd(json!({"person": "P-1", "title": "CTO"})))
        .await
        .unwrap();
    let _ = c;
    let u = last(&fx, "crm.company.updated").await;
    assert_eq!(
        u.payload["changes"]["contacts"],
        json!({"from": [], "to": ["P-1"]})
    );

    // Deal paths.
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    let moved = fx
        .service
        .move_deal(
            &cx,
            "D-1",
            cmd(json!({"stage": "demo"})),
            Some(deal.version),
        )
        .await
        .unwrap();
    let s = last(&fx, "crm.deal.stage_changed").await;
    assert_eq!(
        (s.subject.as_str(), s.version),
        ("D-1", moved.version.get())
    );
    assert_eq!(s.payload["from_stage"], "inbound");
    assert_eq!(s.facets["stage"], "demo");
    let u = last(&fx, "crm.deal.updated").await;
    assert_eq!(u.version, moved.version.get());
    let patched = fx
        .service
        .update_deal(&cx, "D-1", cmd(json!({"owner_id": user(3)})), None)
        .await
        .unwrap();
    let o = last(&fx, "crm.deal.owner_changed").await;
    assert_eq!(o.version, patched.version.get());
    assert_eq!(o.payload["to"], json!(user(3)));
    assert_eq!(o.facets["owner_id"], json!(user(3)));
    let closed = fx
        .service
        .close_deal(
            &cx,
            "D-1",
            cmd(json!({"outcome": "lost", "reason": "No budget"})),
            None,
        )
        .await
        .unwrap();
    let x = last(&fx, "crm.deal.closed").await;
    assert_eq!(x.version, closed.version.get());
    assert_eq!(x.payload["reason"], "No budget");
    assert_eq!(x.facets["status"], "lost");
    assert_eq!(x.facets["stage_kind"], "lost");
    let reopened = fx
        .service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "pilot"})), None)
        .await
        .unwrap();
    let x = last(&fx, "crm.deal.reopened").await;
    assert_eq!(x.version, reopened.version.get());
    assert_eq!(x.payload["from_outcome"], "lost");
    assert_eq!(x.facets["status"], "open");

    // Delete and restore cascade to the deals, one event each.
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    let cd = last(&fx, "crm.company.deleted").await;
    let dd = last(&fx, "crm.deal.deleted").await;
    assert_eq!(cd.subject, "C-1");
    assert_eq!(dd.subject, "D-1");
    assert_eq!(dd.version, reopened.version.get() + 1);
    fx.service.restore_company(&cx, "C-1").await.unwrap();
    let cr = last(&fx, "crm.company.restored").await;
    let dr = last(&fx, "crm.deal.restored").await;
    assert_eq!(cr.version, cd.version + 1);
    assert_eq!(dr.version, dd.version + 1);
    for (a, b) in [(&cd, &cr), (&dd, &dr)] {
        assert_eq!(a.acl, b.acl);
    }

    // No payload, facet or ACL carries contact details, and no payload names a task.
    for kind in ALL {
        for row in rows(&fx, kind).await {
            let text = format!("{} {} {}", row.payload, row.facets, row.acl);
            for secret in ["jonas@", "010 4242", "555 0101", "linkedin.example"] {
                assert!(!text.contains(secret), "{kind}: {text}");
            }
            assert!(!text.contains("next_action"), "{kind}: {text}");
        }
    }
    let sizes: i64 = fx
        .scalar("SELECT COALESCE(max(octet_length(payload::text)), 0)::bigint FROM events.outbox WHERE type LIKE 'crm.%'")
        .await;
    assert!(sizes < 65_536, "{sizes}");
    // The failed write of another caller emitted nothing.
    let before = rows(&fx, "crm.company.updated").await.len();
    let guest = fx.cx(crate::support::guest(3));
    assert!(
        fx.service
            .update_company(&guest, "C-1", cmd(json!({"source": "x"})), None)
            .await
            .is_err()
    );
    assert_eq!(rows(&fx, "crm.company.updated").await.len(), before);
    let _ = member(1);
}

#[tokio::test]
async fn one_activity_entry_per_write_and_deal_entries_show_under_the_company() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"source": "Conference"})), None)
        .await
        .unwrap();
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Jonas Example"})))
        .await
        .unwrap();
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    fx.service.restore_company(&cx, "C-1").await.unwrap();
    wrapt_testkit::events::drain(&fx.events, fx.test.db())
        .await
        .unwrap();
    // Every activity-typed outbox row has exactly one entry; signals have none.
    for kind in ACTIVITY {
        let events = fx.events(kind).await.len();
        let entries: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events.activity a JOIN events.outbox o ON o.id = a.event_id WHERE o.type = $1",
        )
        .bind(kind)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(entries, i64::try_from(events).unwrap(), "{kind}");
    }
    let signals: i64 = fx
        .scalar("SELECT count(*) FROM events.activity a JOIN events.outbox o ON o.id = a.event_id WHERE o.type IN ('crm.deal.stage_changed', 'crm.deal.deleted', 'crm.company.hidden')")
        .await;
    assert_eq!(signals, 0);
    // `activity:C-1` is the company's own entries plus its deals'.
    let company: Uuid = fx
        .scalar("SELECT id FROM crm.company WHERE number = 1")
        .await;
    let shown: Vec<String> = sqlx::query_scalar(
        "SELECT summary FROM events.activity WHERE subject_id = $1 OR $1 = ANY(related_ids) ORDER BY occurred_at, id",
    )
    .bind(company)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(shown.iter().any(|s| s.contains("[[D-1]]")), "{shown:?}");
    assert!(shown.iter().any(|s| s.contains("[[C-1]]")), "{shown:?}");
    assert!(shown.iter().all(|s| !s.contains("Kestrel")), "{shown:?}");
    // The person's entry is not under the company.
    assert!(shown.iter().all(|s| !s.contains("[[P-1]]")));
}

#[tokio::test]
async fn payloads_stay_within_64_kib_at_maximum_sizes() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let long_name = "N".repeat(200);
    let other = "x".repeat(300);
    let agents: Vec<String> = (0..40).map(|i| format!("{other}{i}")).collect();
    let c = fx
        .service
        .create_company(
            &cx,
            cmd(
                json!({"name": long_name, "website": "kestrel-robotics.example",
                       "source": "s".repeat(500), "deal": {},
                       "custom": {"use_cases": agents, "industry": ["Retail"]}}),
            ),
        )
        .await
        .unwrap();
    assert!(c.custom.get("use_cases").is_some());
    for kind in ["crm.company.created", "crm.deal.created"] {
        let size: i64 = sqlx::query_scalar(
            "SELECT max(octet_length(payload::text))::bigint FROM events.outbox WHERE type = $1",
        )
        .bind(kind)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert!(size < 65_536, "{kind}: {size}");
    }
}
