//! Persons, emails and contacts (CC4 B4, D4).

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Version;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{CrmError, PersonStatus};

use crate::support::{Fx, cmd, guest, member, pii_member};

fn pointer(e: CrmError, expected: &str) {
    let CrmError::Invalid(errors) = e else {
        panic!("expected field errors, got {e:?}")
    };
    assert!(errors.iter().any(|e| e.pointer == expected), "{errors:?}");
}

#[tokio::test]
async fn create_stores_normalised_emails_with_a_match_key_and_one_primary() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let p = fx
        .service
        .create_person(
            &cx,
            cmd(json!({
                "full_name": "  Jonas Example ",
                "emails": [
                    {"email": "Jonas+Demo@Kestrel-Robotics.example"},
                    {"email": "j.o.n.a.s@Gmail.com"}
                ],
                "phone": "+1 (555) 010-4242",
                "linkedin_url": "https://www.linkedin.example/in/jonas"
            })),
        )
        .await
        .unwrap();
    assert_eq!(p.key, "P-1");
    assert_eq!(p.url, "/crm/people/P-1");
    assert_eq!(p.full_name.as_deref(), Some("Jonas Example"));
    assert_eq!(p.status, PersonStatus::Active);
    assert_eq!(p.version, Version::INITIAL);
    let emails: Vec<_> = p
        .emails
        .iter()
        .map(|e| (e.email.as_str(), e.primary))
        .collect();
    assert_eq!(
        emails,
        [
            ("jonas+demo@kestrel-robotics.example", true),
            ("j.o.n.a.s@gmail.com", false)
        ]
    );
    assert_eq!(p.phone.as_deref(), Some("+1 (555) 010-4242"));
    assert!(!p.pii_masked);
    let rows = sqlx::query(
        "SELECT email, match_key, is_primary FROM crm.person_email ORDER BY is_primary DESC",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let stored: Vec<(String, String, bool)> = rows
        .iter()
        .map(|r| (r.get("email"), r.get("match_key"), r.get("is_primary")))
        .collect();
    assert_eq!(
        stored,
        [
            (
                "jonas+demo@kestrel-robotics.example".into(),
                "jonas@kestrel-robotics.example".into(),
                true
            ),
            (
                "j.o.n.a.s@gmail.com".into(),
                "jonas@gmail.com".into(),
                false
            ),
        ]
    );
    let title: String = fx
        .scalar("SELECT title FROM graph.entity WHERE prefix = 'P' AND number = 1")
        .await;
    assert_eq!(title, "Jonas Example");
    // A person with a name only needs no class.
    let plain = fx
        .service
        .create_person(&fx.cx(member(2)), cmd(json!({"full_name": "Mara Example"})))
        .await
        .unwrap();
    assert_eq!(plain.key, "P-2");
    assert!(plain.emails.is_empty());
    assert!(!plain.pii_masked);
}

#[tokio::test]
async fn an_email_held_by_another_person_is_a_conflict_that_names_it() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Jonas", "emails": [{"email": "jonas@kestrel-robotics.example"}]})))
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .create_person(&cx, cmd(json!({"full_name": "Impostor", "emails": [{"email": "JONAS@kestrel-robotics.example"}]})))
            .await
            .unwrap_err(),
        CrmError::Conflict {
            existing: Some("P-1".into())
        }
    );
    assert_eq!(fx.count("person").await, 1);
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Mara", "emails": [{"email": "mara@kestrel-robotics.example"}]})))
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .update_person(
                &cx,
                "P-2",
                cmd(json!({"emails": [{"email": "mara@kestrel-robotics.example"}, {"email": "jonas@kestrel-robotics.example"}]})),
                None
            )
            .await
            .unwrap_err(),
        CrmError::Conflict {
            existing: Some("P-1".into())
        }
    );
    // The failed replacement left Mara's emails alone.
    let mara = fx.service.person(&cx, "P-2").await.unwrap();
    assert_eq!(mara.emails.len(), 1);
}

#[tokio::test]
async fn bad_email_lists_are_422_with_pointers() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let e = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "X", "emails": [{"email": "nope"}]})),
        )
        .await
        .unwrap_err();
    pointer(e, "/emails/0/email");
    let e = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "X", "emails": [{"email": "a@x.example"}, {"email": "A@x.example"}]})),
        )
        .await
        .unwrap_err();
    pointer(e, "/emails/1/email");
    let e = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "X", "emails": [{"email": "a@x.example", "primary": true}, {"email": "b@x.example", "primary": true}]})),
        )
        .await
        .unwrap_err();
    pointer(e, "/emails");
    for name in ["", "   ", &"n".repeat(201)] {
        let e = fx
            .service
            .create_person(&cx, cmd(json!({"full_name": name})))
            .await
            .unwrap_err();
        pointer(e, "/full_name");
    }
    let e = fx
        .service
        .create_person(&cx, cmd(json!({"full_name": "X", "phone": "call me"})))
        .await
        .unwrap_err();
    pointer(e, "/phone");
    let e = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "X", "linkedin_url": "javascript:1"})),
        )
        .await
        .unwrap_err();
    pointer(e, "/linkedin_url");
    assert_eq!(fx.count("person").await, 0);
}

#[tokio::test]
async fn contacts_are_added_updated_and_removed_with_one_primary_per_company() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    // A new person on the spot, and an existing one.
    let jonas = fx
        .service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({
                "person": {"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}]},
                "title": "CTO",
                "is_primary_contact": true
            })),
        )
        .await
        .unwrap();
    assert_eq!(jonas.person.key, "P-1");
    assert_eq!(jonas.title.as_deref(), Some("CTO"));
    assert!(jonas.is_primary_contact);
    assert!(jonas.is_current);
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Mara Example"})))
        .await
        .unwrap();
    let mara = fx
        .service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({"person": "P-2", "title": "Head of QA", "is_primary_contact": true})),
        )
        .await
        .unwrap();
    assert!(mara.is_primary_contact);
    // The previous primary was demoted: one per company.
    let company = fx.service.company(&cx, "C-1").await.unwrap();
    let flags: Vec<_> = company
        .contacts
        .iter()
        .map(|c| (c.person.key.as_str(), c.is_primary_contact))
        .collect();
    assert_eq!(flags, [("P-2", true), ("P-1", false)]);
    // The same person twice is a conflict.
    assert_eq!(
        fx.service
            .add_contact(&cx, "C-1", cmd(json!({"person": "P-2"})))
            .await
            .unwrap_err(),
        CrmError::Conflict { existing: None }
    );
    // Update: promote the other, change the title, end the employment.
    let updated = fx
        .service
        .update_contact(
            &cx,
            "C-1",
            "P-1",
            cmd(json!({"is_primary_contact": true, "title": null})),
        )
        .await
        .unwrap();
    assert!(updated.is_primary_contact);
    assert_eq!(updated.title, None);
    let ended = fx
        .service
        .update_contact(&cx, "C-1", "P-2", cmd(json!({"is_current": false})))
        .await
        .unwrap();
    assert!(!ended.is_current);
    let p2 = fx.service.person(&cx, "P-2").await.unwrap();
    assert_eq!(p2.companies.len(), 1);
    assert!(!p2.companies[0].is_current);
    let primaries: i64 = fx
        .scalar("SELECT count(*) FROM crm.affiliation WHERE is_primary_contact")
        .await;
    assert_eq!(primaries, 1);
    // Remove: the link goes, the person stays.
    fx.service.remove_contact(&cx, "C-1", "P-2").await.unwrap();
    assert_eq!(
        fx.service
            .remove_contact(&cx, "C-1", "P-2")
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service.person(&cx, "P-2").await.unwrap().companies.len(),
        0
    );
    assert_eq!(
        fx.service
            .update_contact(&cx, "C-1", "P-2", cmd(json!({"is_current": true})))
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service
            .add_contact(&cx, "C-1", cmd(json!({"person": "P-99"})))
            .await
            .unwrap_err()
            .clone(),
        CrmError::Invalid(vec![wrapt_core::FieldError::new(
            "/person",
            "invalid_value",
            "The person must be an existing person."
        )])
    );
    // Company events carry person keys only.
    let updates = fx.events("crm.company.updated").await;
    assert!(!updates.is_empty());
    let first: Value = updates[0].get("payload");
    assert_eq!(first["changes"]["contacts"]["to"], json!(["P-1"]));
}

#[tokio::test]
async fn creating_a_person_never_affiliates_it_and_free_mail_persons_stay_unaffiliated() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    for email in ["jonas@kestrel-robotics.example", "freelancer@gmail.com"] {
        fx.service
            .create_person(
                &cx,
                cmd(json!({"full_name": "Someone", "emails": [{"email": email}]})),
            )
            .await
            .unwrap();
    }
    assert_eq!(fx.count("affiliation").await, 0);
    assert!(
        fx.service
            .person(&cx, "P-2")
            .await
            .unwrap()
            .companies
            .is_empty()
    );
}

#[tokio::test]
async fn updating_a_person_replaces_emails_keeps_the_graph_title_and_counts_in_events_only() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    let p = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}]})),
        )
        .await
        .unwrap();
    let updated = fx
        .service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({
                "full_name": "Jonas E. Example",
                "emails": [{"email": "jonas@kestrel.example"}, {"email": "jonas@kestrel-robotics.example", "primary": true}],
                "phone": "+1 555 010 4242",
                "custom": {}
            })),
            Some(p.version),
        )
        .await
        .unwrap();
    assert_eq!(updated.full_name.as_deref(), Some("Jonas E. Example"));
    let emails: Vec<_> = updated
        .emails
        .iter()
        .map(|e| (e.email.as_str(), e.primary))
        .collect();
    assert_eq!(
        emails,
        [
            ("jonas@kestrel-robotics.example", true),
            ("jonas@kestrel.example", false)
        ]
    );
    let title: String = fx
        .scalar("SELECT title FROM graph.entity WHERE prefix = 'P' AND number = 1")
        .await;
    assert_eq!(title, "Jonas E. Example");
    // Events carry counts and flags, never values.
    let all: Vec<sqlx::postgres::PgRow> = sqlx::query(
        "SELECT payload::text AS p, facets::text AS f FROM events.outbox WHERE type LIKE 'crm.%'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(!all.is_empty());
    for row in &all {
        let (p, f): (String, Option<String>) = (row.get("p"), row.get("f"));
        for secret in ["kestrel", "@", "555", "Jonas"] {
            assert!(!p.contains(secret), "{secret} in {p}");
            assert!(
                !f.clone().unwrap_or_default().contains(secret),
                "{secret} in {f:?}"
            );
        }
    }
    let events = fx.events("crm.person.updated").await;
    let payload: Value = events.last().unwrap().get("payload");
    assert_eq!(payload["changes"]["name_changed"], json!(true));
    assert_eq!(payload["changes"]["phone_changed"], json!(true));
    assert_eq!(
        payload["changes"]["emails"],
        json!({"from_count": 1, "to_count": 2})
    );
    // The same replacement again changes nothing.
    let same = fx
        .service
        .update_person(&cx, "P-1", cmd(json!({"emails": [{"email": "jonas@kestrel.example"}, {"email": "jonas@kestrel-robotics.example", "primary": true}]})), None)
        .await
        .unwrap();
    assert_eq!(same.version, updated.version);
}

#[tokio::test]
async fn person_writes_check_versions_agents_guests_and_erased_rows() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let p = fx
        .service
        .create_person(&cx, cmd(json!({"full_name": "Jonas Example"})))
        .await
        .unwrap();
    let renamed = fx
        .service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({"full_name": "Jonas B. Example"})),
            Some(p.version),
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .update_person(
                &cx,
                "P-1",
                cmd(json!({"full_name": "Stale"})),
                Some(p.version)
            )
            .await
            .unwrap_err(),
        CrmError::VersionConflict {
            current: renamed.version
        }
    );
    let agent = fx.agent_cx(AgentKind::Thread, true);
    assert_eq!(
        fx.service
            .update_person(&agent, "P-1", cmd(json!({"full_name": "By agent"})), None)
            .await
            .unwrap_err(),
        CrmError::PreconditionRequired
    );
    let by_agent = fx
        .service
        .update_person(
            &agent,
            "P-1",
            cmd(json!({"full_name": "By agent"})),
            Some(renamed.version),
        )
        .await
        .unwrap();
    assert_eq!(by_agent.full_name.as_deref(), Some("By agent"));
    assert_eq!(
        fx.service
            .person(&fx.cx(guest(3)), "P-1")
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    // An erased person is shown as a tombstone and cannot be edited.
    sqlx::query("UPDATE crm.person SET status = 'erased', full_name = NULL WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let erased = fx.service.person(&cx, "P-1").await.unwrap();
    assert_eq!(erased.status, PersonStatus::Erased);
    assert_eq!(erased.full_name.as_deref(), Some("Erased person"));
    let e = fx
        .service
        .update_person(&cx, "P-1", cmd(json!({"full_name": "Back"})), None)
        .await
        .unwrap_err();
    pointer(e, "/status");
}

/// PJ8a: an email taken between the check and the insert is refused by the per-project unique
/// index (the global primary key is gone) and still answers with a conflict.
#[tokio::test]
async fn an_email_taken_in_the_same_project_between_check_and_insert_is_still_a_conflict() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_person(&cx, cmd(json!({"full_name": "Holder", "emails": [{"email": "holder@kestrel-robotics.example"}]})))
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION crm.race_email() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF NEW.email = 'race@kestrel-robotics.example' AND pg_trigger_depth() = 1 THEN
                INSERT INTO crm.person_email (email, match_key, person_id, source, project_id)
                SELECT NEW.email, NEW.match_key, p.id, 'manual', NEW.project_id FROM crm.person p WHERE p.number = 1;
            END IF;
            RETURN NEW; END $$;
         CREATE TRIGGER race_email BEFORE INSERT ON crm.person_email
            FOR EACH ROW EXECUTE FUNCTION crm.race_email();",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = fx
        .service
        .create_person(&cx, cmd(json!({"full_name": "Racer", "emails": [{"email": "race@kestrel-robotics.example"}]})))
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::Conflict { .. }), "{e:?}");
    assert_eq!(fx.count("person").await, 1);
}
