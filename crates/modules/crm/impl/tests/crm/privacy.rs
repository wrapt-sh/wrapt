//! The CRM's privacy handler (CC4 H1, D17, C15): find, export, erase in both modes, the erased
//! identifiers that stop matching from recreating a person, redaction of the CRM-owned copies
//! that keep their fences, and the non-destructive expiry.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{Timestamp, Version};
use wrapt_crm_api::{
    CreatePolicy, CrmError, CrmPrivacy, Cutoffs, EraseMode, EraseReport, SubjectIdentifiers,
};
use wrapt_shell_api::{
    ApplyCall, Attempt, Operation, ProposalClass, ProposalId, ProposalState, ProposalView, Settled,
    Target,
};

use crate::support::{Fx, agent, cmd, member, pii_member, user};

const NAME: &str = "Jonas Example";
const EMAIL: &str = "jonas@kestrel-robotics.example";
const GMAIL: &str = "j.o.n.a.s@gmail.com";
const PHONE: &str = "+1 555 0142";
const LINKEDIN: &str = "https://www.linkedin.example/in/jonas";

fn privacy(fx: &Fx) -> Arc<dyn CrmPrivacy> {
    wrapt_crm::privacy(fx.deps.clone())
}

fn by_ref(key: &str) -> SubjectIdentifiers {
    SubjectIdentifiers {
        emails: Vec::new(),
        person_refs: vec![key.to_owned()],
    }
}

fn by_email(email: &str) -> SubjectIdentifiers {
    SubjectIdentifiers {
        emails: vec![email.to_owned()],
        person_refs: Vec::new(),
    }
}

/// Kestrel (C-1) with Jonas (P-1: two addresses, phone, LinkedIn, custom) and Maya (P-2), and
/// Northwind (C-2) with a deal.
async fn world(fx: &Fx) {
    let cx = fx.cx(pii_member(1));
    for body in [
        json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"}),
        json!({"name": "Northwind Logistics", "website": "northwind-logistics.example", "deal": {}}),
    ] {
        fx.service.create_company(&cx, cmd(body)).await.unwrap();
    }
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({
                "person": {
                    "full_name": NAME,
                    "emails": [{"email": EMAIL, "primary": true}, {"email": GMAIL}],
                    "phone": PHONE,
                    "linkedin_url": LINKEDIN
                },
                "title": "CTO",
                "is_primary_contact": true
            })),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd(json!({"person": {"full_name": "Maya Example", "emails": [{"email": "maya@northwind-logistics.example", "primary": true}]}})),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE crm.person SET custom = '{\"hobby\": \"gliding\"}' WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn text(fx: &Fx, sql: &'static str) -> String {
    let rows: Vec<Value> = sqlx::query_scalar(sql)
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    serde_json::to_string(&rows).unwrap()
}

fn no_pii(haystack: &str) {
    for secret in [
        NAME,
        EMAIL,
        GMAIL,
        "555 0142",
        "linkedin.example",
        "gliding",
        "jonas@",
    ] {
        assert!(
            !haystack.to_lowercase().contains(&secret.to_lowercase()),
            "{secret} in {haystack}"
        );
    }
}

/// Meeting items, decisions, an override, a company suggestion and a tool replay that mention Jonas.
async fn traces(fx: &Fx) {
    let cx = fx.cx(member(1));
    fx.service
        .set_override(
            &cx,
            cmd(json!({"subject_kind": "email", "subject_key": EMAIL, "target": "C-2"})),
        )
        .await
        .unwrap();
    fx.service
        .match_participants(
            &cx,
            cmd(json!({
                "meeting_ref": "M-1", "owner_id": user(2),
                "participants": [{"email": "jonas+demo@kestrel-robotics.example", "display_name": NAME}, {"email": "maya@northwind-logistics.example"}]
            })),
        )
        .await
        .unwrap();
    let company: Uuid = fx
        .scalar("SELECT id FROM crm.company WHERE number = 1")
        .await;
    let person: Uuid = fx
        .scalar("SELECT id FROM crm.person WHERE number = 1")
        .await;
    for (n, payload, who) in [
        (1, json!({"name": NAME, "role": "CTO"}), Some(person)),
        (
            2,
            json!({"note": format!("Followed up with {EMAIL} and {NAME}"), "title": "Kestrel call"}),
            None,
        ),
    ] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, person_id, occurred_at, kind, source_module, \
             visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) \
             VALUES ($1,$2,$3,now(),'meeting.held','meetings','C-1',$2,$4,$5,now())",
        )
        .bind(Uuid::now_v7())
        .bind(company)
        .bind(who)
        .bind(format!("seed:{n}"))
        .bind(payload)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO crm.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) \
         VALUES ('user:x','k-1','crm.add_contact','h',$1,now())",
    )
    .bind(json!({"status": "applied", "ref": "P-1", "person": {"full_name": NAME, "phone": PHONE, "emails": [EMAIL]}}))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn find_counts_what_each_store_holds_and_export_bundles_it() {
    let fx = Fx::new().await;
    world(&fx).await;
    traces(&fx).await;
    let p = privacy(&fx);
    let cx = fx.system_cx();
    assert_eq!(p.module(), "crm");
    let found = p.find(&cx, &by_ref("P-1")).await.unwrap();
    let count = |store: &str| found.iter().filter(|f| f.store == store).count();
    assert_eq!(count("person"), 1);
    assert_eq!(count("person_email"), 2);
    assert_eq!(count("affiliation"), 1);
    assert_eq!(count("match_override"), 1);
    assert_eq!(count("match_decision"), 1);
    assert_eq!(count("timeline_item"), 2);
    assert_eq!(count("tool_request"), 1);
    assert!(count("field_source") >= 1);
    // The same subject by address, also through a variant.
    let again = p
        .find(&cx, &by_email("Jonas+x@kestrel-robotics.example"))
        .await
        .unwrap();
    assert_eq!(again.len(), found.len());
    // Another person's rows are not Jonas's.
    let maya = p.find(&cx, &by_ref("P-2")).await.unwrap();
    assert_eq!(maya.iter().filter(|f| f.store == "person_email").count(), 1);
    assert!(
        p.find(&cx, &by_email("nobody@kestrel-robotics.example"))
            .await
            .unwrap()
            .is_empty()
    );
    let bundle = p.export(&cx, &by_ref("P-1")).await.unwrap();
    let all = serde_json::to_string(&bundle.documents).unwrap();
    for needle in [NAME, EMAIL, GMAIL, PHONE, LINKEDIN, "gliding", "P-1"] {
        assert!(all.contains(needle), "{needle}");
    }
    assert!(!all.contains("Maya"));
}

async fn erase_in(mode: EraseMode) {
    let fx = Fx::new().await;
    world(&fx).await;
    traces(&fx).await;
    let p = privacy(&fx);
    let cx = fx.system_cx();
    let report = p.erase(&cx, &by_ref("P-1"), mode).await.unwrap();
    assert_eq!(
        report,
        EraseReport {
            subjects: vec!["P-1".into()]
        }
    );
    // The tombstone.
    let row = sqlx::query("SELECT status, full_name, phone, linkedin_url, title, custom FROM crm.person WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    use sqlx::Row;
    assert_eq!(row.get::<String, _>("status"), "erased");
    for column in ["full_name", "phone", "linkedin_url", "title"] {
        assert_eq!(row.get::<Option<String>, _>(column), None, "{column}");
    }
    assert_eq!(row.get::<Value, _>("custom"), json!({}));
    let state: String = fx
        .scalar("SELECT state FROM graph.entity WHERE id = (SELECT id FROM crm.person WHERE number = 1)")
        .await;
    assert_eq!(state, "erased");
    // Emails, affiliations and the email override are gone; Maya is untouched.
    assert_eq!(fx.count("person_email").await, 1);
    assert_eq!(fx.count("affiliation").await, 1);
    assert_eq!(fx.count("person").await, 2);
    let overrides: i64 = fx.scalar("SELECT count(*) FROM crm.match_override").await;
    assert_eq!(overrides, 0);
    // Decisions and timeline payloads are pseudonymised.
    let decisions = text(&fx, "SELECT to_jsonb(d) FROM crm.match_decision d").await;
    no_pii(&decisions);
    assert!(decisions.contains("External participant"));
    let timeline = text(&fx, "SELECT payload FROM crm.timeline_item").await;
    no_pii(&timeline);
    assert!(timeline.contains("External participant"));
    assert!(
        timeline.contains("Kestrel call"),
        "unrelated text stays: {timeline}"
    );
    let evidence = text(&fx, "SELECT to_jsonb(f) FROM crm.field_source f WHERE entity_id = (SELECT id FROM crm.person WHERE number = 1)").await;
    no_pii(&evidence);
    let replay = text(&fx, "SELECT result FROM crm.tool_request").await;
    no_pii(&replay);
    assert!(replay.contains("[erased]"));
    // Only a keyed hash of the match keys is kept.
    let hashes: i64 = fx
        .scalar("SELECT count(*) FROM crm.erased_identifier")
        .await;
    assert_eq!(hashes, 2);
    let dump = text(&fx, "SELECT to_jsonb(e) FROM crm.erased_identifier e").await;
    no_pii(&dump);
    // Erasing again is quiet and changes nothing.
    let again = p.erase(&cx, &by_ref("P-1"), mode).await.unwrap();
    assert_eq!(again.subjects, vec!["P-1".to_owned()]);
    let hashes: i64 = fx
        .scalar("SELECT count(*) FROM crm.erased_identifier")
        .await;
    assert_eq!(hashes, 2);
}

#[tokio::test]
async fn erase_leaves_a_tombstone_and_pseudonymises_shared_records_in_delete_mode() {
    erase_in(EraseMode::Delete).await;
}

#[tokio::test]
async fn erase_leaves_a_tombstone_and_pseudonymises_shared_records_in_pseudonymize_mode() {
    erase_in(EraseMode::Pseudonymize).await;
}

fn view(target: (&str, Uuid, Version), payload: Value) -> ProposalView {
    let proposer = agent(1, wrapt_core::actor::AgentKind::Thread, false).0;
    ProposalView {
        id: ProposalId::new(),
        key: "PC-7".parse().unwrap(),
        kind: "crm.field".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: target.0.parse().unwrap(),
            id: target.1,
        }),
        base_version: Some(target.2),
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: proposer.user_id(),
        proposer,
    }
}

#[tokio::test]
async fn erasure_after_an_override_and_an_applied_phone_proposal_leaves_no_value_and_the_fence_holds()
 {
    let fx = Fx::new().await;
    world(&fx).await;
    traces(&fx).await;
    let person = fx
        .service
        .person(&fx.cx(pii_member(1)), "P-1")
        .await
        .unwrap();
    let h = wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "crm.field")
        .unwrap();
    let v = view(
        ("P-1", person.id.as_uuid(), person.version),
        json!({"changes": {"phone": "+1 555 0199"}}),
    );
    let holder = fx.cx(pii_member(2));
    let applied = h
        .apply(
            &holder,
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(applied.inverse["fields"]["phone"], json!(PHONE));
    let ledger = text(&fx, "SELECT result FROM crm.apply_ledger").await;
    assert!(
        ledger.contains("555 0142"),
        "the inverse holds the old phone before erasure"
    );
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    for sql in [
        "SELECT to_jsonb(m) FROM crm.match_override m",
        "SELECT result FROM crm.apply_ledger",
        "SELECT result FROM crm.tool_request",
    ] {
        let t = text(&fx, sql).await;
        no_pii(&t);
        assert!(!t.contains("555 0199"), "{t}");
    }
    // The row, its fence and its outcome stay: a replay and a settle return only the redacted result.
    let rows: i64 = fx
        .scalar(
            "SELECT count(*) FROM crm.apply_ledger WHERE result IS NOT NULL AND fenced_through = 0",
        )
        .await;
    assert_eq!(rows, 1);
    let replay = h
        .apply(
            &holder,
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(2),
            },
        )
        .await
        .unwrap();
    assert_eq!(replay.inverse["fields"]["phone"], json!("[erased]"));
    assert_eq!(replay.version, applied.version);
    let Settled::Applied(settled) = h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap()
    else {
        panic!("settle lost the outcome");
    };
    assert_eq!(settled, replay);
    let phone: Option<String> = fx
        .scalar("SELECT phone FROM crm.person WHERE number = 1")
        .await;
    assert_eq!(phone, None, "a replay never writes the tombstone");
}

#[tokio::test]
async fn matching_never_recreates_an_erased_person() {
    let fx = Fx::new().await;
    world(&fx).await;
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Pseudonymize)
        .await
        .unwrap();
    let before = fx.count("person").await;
    let cx = fx.cx(member(1));
    for email in [
        EMAIL,
        "Jonas+demo@Kestrel-Robotics.example",
        "jonas@gmail.com",
        GMAIL,
        "jonas+x@googlemail.com",
    ] {
        let r = fx
            .service
            .resolve_person(&cx, email, Some(NAME), CreatePolicy::IfCompanyKnown)
            .await
            .unwrap();
        assert!(r.person.is_none() && !r.created, "{email}");
    }
    let m = fx
        .service
        .match_participants(
            &cx,
            cmd(json!({
                "meeting_ref": "M-2", "owner_id": user(2),
                "participants": [{"email": EMAIL, "display_name": NAME}, {"email": "jonas+z@kestrel-robotics.example"}, {"email": "jonas+q@gmail.com"}]
            })),
        )
        .await
        .unwrap();
    assert!(m.persons.is_empty());
    assert_eq!(fx.count("person").await, before);
    assert_eq!(fx.count("person_email").await, 1);
    // An erasure by address alone is remembered as well, though no person held it.
    privacy(&fx)
        .erase(
            &fx.system_cx(),
            &by_email("stranger@kestrel-robotics.example"),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    let r = fx
        .service
        .resolve_person(
            &cx,
            "stranger@kestrel-robotics.example",
            None,
            CreatePolicy::IfCompanyKnown,
        )
        .await
        .unwrap();
    assert!(r.person.is_none() && !r.created);
}

#[tokio::test]
async fn expire_erases_nothing_and_lists_only_non_customer_persons_without_deals() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    for body in [
        json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"}),
        json!({"name": "Northwind Logistics", "website": "northwind-logistics.example", "deal": {}}),
        json!({"name": "Driftwood CMS", "website": "driftwood.example", "relationship": "customer"}),
    ] {
        fx.service.create_company(&cx, cmd(body)).await.unwrap();
    }
    for (company, name, email) in [
        ("C-1", "Old Prospect", "old@kestrel-robotics.example"),
        ("C-2", "Old Dealer", "dealer@northwind-logistics.example"),
        ("C-3", "Old Customer", "customer@driftwood.example"),
        ("C-1", "Fresh Prospect", "fresh@kestrel-robotics.example"),
    ] {
        fx.service
            .add_contact(
                &cx,
                company,
                cmd(json!({"person": {"full_name": name, "emails": [{"email": email}]}})),
            )
            .await
            .unwrap();
    }
    fx.service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Loner", "emails": [{"email": "loner@elsewhere.example"}]})),
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE crm.person SET last_seen_at = '2020-01-01T00:00:00Z' WHERE number IN (1,2,3,5)",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cutoff: Timestamp = "2024-01-01T00:00:00Z".parse().unwrap();
    let report = privacy(&fx)
        .expire(
            &fx.system_cx(),
            &Cutoffs {
                persons_last_seen_before: cutoff,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        report.review_candidates,
        vec!["P-1".to_owned(), "P-5".to_owned()]
    );
    // Nothing was changed.
    let active: i64 = fx
        .scalar("SELECT count(*) FROM crm.person WHERE status = 'active'")
        .await;
    assert_eq!(active, 5);
    assert_eq!(fx.count("person_email").await, 5);
    assert_eq!(
        fx.scalar::<i64>("SELECT count(*) FROM crm.erased_identifier")
            .await,
        0
    );
}

#[tokio::test]
async fn every_method_runs_as_system_only() {
    let fx = Fx::new().await;
    world(&fx).await;
    let p = privacy(&fx);
    let cutoffs = Cutoffs {
        persons_last_seen_before: "2030-01-01T00:00:00Z".parse().unwrap(),
    };
    for cx in [
        fx.cx(member(1)),
        fx.cx(pii_member(1)),
        fx.agent_cx(wrapt_core::actor::AgentKind::Thread, true),
    ] {
        assert!(matches!(
            p.find(&cx, &by_ref("P-1")).await,
            Err(CrmError::Forbidden)
        ));
        assert!(matches!(
            p.export(&cx, &by_ref("P-1")).await,
            Err(CrmError::Forbidden)
        ));
        assert!(matches!(
            p.erase(&cx, &by_ref("P-1"), EraseMode::Delete).await,
            Err(CrmError::Forbidden)
        ));
        assert!(matches!(
            p.expire(&cx, &cutoffs).await,
            Err(CrmError::Forbidden)
        ));
    }
    assert_eq!(
        fx.scalar::<String>("SELECT status FROM crm.person WHERE number = 1")
            .await,
        "active"
    );
}

/// The shared creation and email-assignment paths refuse an erased address,
/// including `crm.create` proposals, which never go through `resolve_person`.
#[tokio::test]
async fn creation_and_email_assignment_refuse_an_erased_address_and_its_aliases() {
    let fx = Fx::new().await;
    world(&fx).await;
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    let before = fx.count("person").await;
    let cx = fx.cx(pii_member(1));
    let handler = wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "crm.create")
        .unwrap();
    let proposer = agent(1, wrapt_core::actor::AgentKind::Thread, false).0;
    for (n, email) in [
        EMAIL,
        "Jonas+demo@Kestrel-Robotics.example",
        "jonas@gmail.com",
        GMAIL,
        "jonas+x@googlemail.com",
    ]
    .into_iter()
    .enumerate()
    {
        let v = ProposalView {
            id: ProposalId::new(),
            key: "PC-9".parse().unwrap(),
            kind: "crm.create".into(),
            class: ProposalClass::EntityCreate,
            state: ProposalState::Pending,
            target: None,
            base_version: None,
            payload: json!({"entity": "contact", "company": "C-1", "person": {"full_name": "Jonas Again", "emails": [{"email": email, "primary": true}]}}),
            edits: None,
            validated: None,
            applied: None,
            created_by: proposer.user_id(),
            proposer: proposer.clone(),
        };
        let err = handler
            .apply(
                &cx,
                &ApplyCall {
                    view: &v,
                    edits: None,
                    attempt: Attempt(u64::try_from(n).unwrap() + 1),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, wrapt_shell_api::ApplyError::Refused { .. }),
            "{email}: {err:?}"
        );
        // The same refusal on the service paths.
        let add = fx
            .service
            .add_contact(
                &cx,
                "C-1",
                cmd(json!({"person": {"full_name": "Jonas Again", "emails": [{"email": email}]}})),
            )
            .await;
        assert!(matches!(add, Err(CrmError::Invalid(_))), "{email}");
        let patch = fx
            .service
            .update_person(&cx, "P-2", cmd(json!({"emails": [{"email": email}]})), None)
            .await;
        assert!(matches!(patch, Err(CrmError::Invalid(_))), "{email}");
    }
    assert_eq!(fx.count("person").await, before);
}

/// Facts carry no person data (CC5 D2, D13), so erasing a person touches no signal row: the
/// payloads of every new kind are byte-identical before and after, and no table the feed writes
/// holds the person's name or addresses.
#[tokio::test]
async fn erasing_a_person_leaves_the_signal_stores_free_of_their_identifiers_and_unchanged() {
    use crate::signals_rules::{
        account, apply, buying, customer, decision, exposure, health, movement, product_account,
        usage,
    };
    let fx = Fx::new().await;
    world(&fx).await;
    traces(&fx).await;
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    sqlx::query("INSERT INTO crm.company_account (namespace, account_id, company_id, link_source, status, linked_at, updated_at) SELECT 'quince', 'ws-1', id, 'manual', 'linked', now(), now() FROM crm.company WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let exp = fx.entity("AB", 14, "Pricing page", "org", &[]).await;
    let mut ab = exposure(14);
    let mut dec = decision(14);
    for fact in [&mut ab, &mut dec] {
        match fact {
            wrapt_crm_api::CompanyFact::AbExposure(f) => f.experiment.id = exp,
            wrapt_crm_api::CompanyFact::AbDecision(f) => f.experiment.id = exp,
            _ => unreachable!(),
        }
    }
    let day: wrapt_crm_api::CompanyFact = cmd(json!({
        "kind": "web_day", "fact_id": {"event_id": Uuid::now_v7()},
        "company": {"domain": "kestrel-robotics.example"}, "date": "2026-10-27", "people": 2,
        "pageviews": 9, "key_pages": ["/pricing"], "sources": ["identified"],
        "as_of": "2026-10-27T23:00:00Z",
    }));
    for fact in [
        day,
        buying(&["/pricing"], 3),
        product_account(&account(1), true, "2026-10-28T09:00:00Z"),
        usage(&account(1), "2026-10-27", 6, "2026-10-27T23:00:00Z"),
        health(&account(1), "at_risk", "2026-10-28T10:00:00Z"),
        customer("cus_1", 45000, "paying", "2026-10-28T10:00:00Z"),
        movement("mv-1", "contraction", -30000, false, false),
        ab,
        dec,
    ] {
        apply(&fx, fact).await;
    }
    let new_items = "SELECT to_jsonb(t) - 'updated_at' FROM crm.timeline_item t \
        WHERE kind IN ('web.day','product.week','revenue.movement','ab.exposure','ab.decision','signal') ORDER BY dedupe_key";
    let before = text(&fx, new_items).await;
    assert!(
        before.contains("web.day") && before.contains("revenue.movement"),
        "{before}"
    );
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(
        text(&fx, new_items).await,
        before,
        "erasing touched a signal payload"
    );
    for sql in [
        new_items,
        "SELECT to_jsonb(t) FROM crm.feed_event t",
        "SELECT to_jsonb(t) FROM crm.product_account t",
        "SELECT to_jsonb(t) FROM crm.account_usage t",
        "SELECT to_jsonb(t) FROM crm.revenue_customer t",
        "SELECT to_jsonb(t) FROM crm.company_account t",
        "SELECT to_jsonb(t) FROM crm.signal_fire t",
        "SELECT to_jsonb(t) FROM crm.signal_delivery t",
        "SELECT to_jsonb(t) FROM crm.signal_rule t",
        "SELECT to_jsonb(t) FROM crm.company_summary t",
    ] {
        no_pii(&text(&fx, sql).await);
    }
}

// ------------------------------------------------------------------- merged identities (CC6 C2)

const JO: &str = "Jo Example";
const JO_EMAIL: &str = "jo@kestrel-robotics.example";
const J_EMAIL: &str = "j.example@kestrel-robotics.example";

/// Four people at three companies. P-1, P-2 and P-3 are one human: P-1 is merged into P-2 and P-2
/// into P-3 (two person merge records). P-3 and Maya (P-4) work at Northwind (C-2).
async fn merged_world(fx: &Fx) {
    use crate::support::pii_admin;
    let cx = fx.cx(pii_member(1));
    for name in ["Kestrel Robotics", "Northwind Logistics", "Orbit Labs"] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name})))
            .await
            .unwrap();
    }
    for (company, name, email) in [
        ("C-1", NAME, EMAIL),
        ("C-1", JO, JO_EMAIL),
        ("C-2", "J. Example", J_EMAIL),
        ("C-2", "Maya Example", "maya@northwind-logistics.example"),
    ] {
        fx.service
            .add_contact(
                &cx,
                company,
                cmd(json!({
                    "person": {"full_name": name, "emails": [{"email": email}]},
                    "title": "CTO"
                })),
            )
            .await
            .unwrap();
    }
    let admin = fx.cx(pii_admin(1));
    for (from, into) in [("P-1", "P-2"), ("P-2", "P-3")] {
        fx.service
            .merge_person(&admin, from, cmd(json!({"into": into})), None)
            .await
            .unwrap();
    }
}

fn stores(found: &[wrapt_crm_api::Finding], store: &str) -> usize {
    found.iter().filter(|f| f.store == store).count()
}

#[tokio::test]
async fn a_request_by_the_survivors_email_or_an_old_key_covers_the_whole_merged_identity() {
    for subject in [by_email(J_EMAIL), by_ref("P-1")] {
        let fx = Fx::new().await;
        merged_world(&fx).await;
        let p = privacy(&fx);
        let cx = fx.system_cx();
        let found = p.find(&cx, &subject).await.unwrap();
        // Three persons (the survivor and both losers), the survivor's three addresses, and
        // both person merge records.
        assert_eq!(stores(&found, "person"), 3, "{found:?}");
        assert_eq!(stores(&found, "person_email"), 3, "{found:?}");
        assert_eq!(stores(&found, "merge_record"), 2, "{found:?}");
        let bundle = p.export(&cx, &subject).await.unwrap();
        let records = bundle
            .documents
            .iter()
            .find(|d| d["store"] == "merge_record")
            .expect("a merge_record document");
        assert_eq!(records["rows"].as_array().unwrap().len(), 2);
        let all = serde_json::to_string(&bundle.documents).unwrap();
        for needle in [NAME, JO, EMAIL, JO_EMAIL, J_EMAIL] {
            assert!(all.contains(needle), "{needle}");
        }
        assert!(!all.contains("Maya"));
        // Erase the identity: every person, both records.
        let report = p.erase(&cx, &subject, EraseMode::Delete).await.unwrap();
        assert_eq!(
            report.subjects,
            vec!["P-1".to_owned(), "P-2".into(), "P-3".into()]
        );
        let statuses: Vec<String> =
            sqlx::query_scalar("SELECT status FROM crm.person ORDER BY number")
                .fetch_all(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(statuses, ["erased", "erased", "erased", "active"]);
        let records: i64 = fx
            .scalar("SELECT count(*) FROM crm.merge_record WHERE entity = 'person'")
            .await;
        assert_eq!(records, 0);
        assert_eq!(fx.count("person_email").await, 1);
        // Nothing of the human is left in any CRM table.
        let dump = text(
            &fx,
            "SELECT to_jsonb(t) FROM crm.timeline_item t UNION ALL SELECT to_jsonb(m) FROM crm.merge_record m \
             UNION ALL SELECT to_jsonb(p) FROM crm.person p UNION ALL SELECT to_jsonb(f) FROM crm.field_source f",
        )
        .await;
        no_pii(&dump);
        assert!(!dump.contains(JO), "{dump}");
        assert!(!dump.contains(J_EMAIL), "{dump}");
        // Maya is untouched.
        let maya: String = fx
            .scalar("SELECT full_name FROM crm.person WHERE number = 4")
            .await;
        assert_eq!(maya, "Maya Example");
    }
}

#[tokio::test]
async fn a_company_merge_snapshot_keeps_the_rest_but_loses_the_erased_persons_entries() {
    use crate::support::pii_admin;
    let fx = Fx::new().await;
    merged_world(&fx).await;
    // C-2 (P-3 and Maya work there) is merged into C-3.
    fx.service
        .merge_company(
            &fx.cx(pii_admin(1)),
            "C-2",
            cmd(json!({"into": "C-3"})),
            None,
        )
        .await
        .unwrap();
    let p = privacy(&fx);
    let cx = fx.system_cx();
    let (p3, maya): (Uuid, Uuid) = (
        fx.scalar("SELECT id FROM crm.person WHERE number = 3")
            .await,
        fx.scalar("SELECT id FROM crm.person WHERE number = 4")
            .await,
    );
    let found = p.find(&cx, &by_email(J_EMAIL)).await.unwrap();
    // Two person records and the one affiliation entry in the company snapshot.
    assert_eq!(stores(&found, "merge_record"), 3, "{found:?}");
    let bundle = p.export(&cx, &by_email(J_EMAIL)).await.unwrap();
    let all = serde_json::to_string(&bundle.documents).unwrap();
    assert!(all.contains(&p3.to_string()));
    assert!(
        !all.contains(&maya.to_string()),
        "Maya's entry is not exported"
    );

    p.erase(&cx, &by_email(J_EMAIL), EraseMode::Delete)
        .await
        .unwrap();
    let record: (Value, Value) =
        sqlx::query_as("SELECT snapshot, moved FROM crm.merge_record WHERE entity = 'company'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let (snapshot, moved) = record;
    let text = snapshot.to_string() + &moved.to_string();
    assert!(!text.contains(&p3.to_string()), "{text}");
    // The rest of the snapshot stays: the company, Maya's affiliation, the other side.
    assert_eq!(snapshot["from"]["company"]["name"], "Northwind Logistics");
    assert_eq!(snapshot["into"]["company"]["name"], "Orbit Labs");
    let affiliations = snapshot["from"]["affiliations"].as_array().unwrap();
    assert_eq!(affiliations.len(), 1);
    assert_eq!(affiliations[0]["person_id"], json!(maya));
    assert!(
        moved["affiliation"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| *v == json!(maya.to_string()))
    );
    // Erasing again changes nothing.
    p.erase(&cx, &by_ref("P-3"), EraseMode::Pseudonymize)
        .await
        .unwrap();
    let after: Value = fx
        .scalar("SELECT snapshot FROM crm.merge_record WHERE entity = 'company'")
        .await;
    assert_eq!(after, snapshot);
}

// ----------------------------------------------------------- merges racing erasure

/// How many backends of the test database wait for a lock right now.
async fn waiting(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT count(DISTINCT l.pid) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE NOT l.granted AND a.datname = current_database()",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_merge_in_flight_when_erasure_starts_is_covered_by_the_erasure() {
    use crate::support::pii_admin;
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics"})))
        .await
        .unwrap();
    for (name, email) in [
        ("Ada Example", "ada@kestrel-robotics.example"),
        ("Ada E. Example", "ada.e@kestrel-robotics.example"),
    ] {
        fx.service
            .add_contact(
                &cx,
                "C-1",
                cmd(json!({"person": {"full_name": name, "emails": [{"email": email}]}})),
            )
            .await
            .unwrap();
    }
    // A separate session holds the merge record table: the merge reaches its INSERT and waits.
    let mut blocker = fx.test.admin().acquire().await.unwrap();
    sqlx::query("BEGIN").execute(&mut *blocker).await.unwrap();
    sqlx::query("LOCK TABLE crm.merge_record IN EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let merge = {
        let (service, cx) = (fx.service.clone(), fx.cx(pii_admin(1)));
        tokio::spawn(async move {
            service
                .merge_person(&cx, "P-1", cmd(json!({"into": "P-2"})), None)
                .await
        })
    };
    wait_for(&fx, 1).await;
    // The erasure of the survivor starts while the merge is open.
    let erase = {
        let p = privacy(&fx);
        let cx = fx.system_cx();
        tokio::spawn(async move { p.erase(&cx, &by_ref("P-2"), EraseMode::Delete).await })
    };
    wait_for(&fx, 2).await;
    sqlx::query("ROLLBACK")
        .execute(&mut *blocker)
        .await
        .unwrap();
    drop(blocker);
    merge.await.unwrap().unwrap();
    let report = erase.await.unwrap().unwrap();
    assert_eq!(report.subjects, vec!["P-1".to_owned(), "P-2".into()]);
    let records: i64 = fx
        .scalar("SELECT count(*) FROM crm.merge_record WHERE entity = 'person'")
        .await;
    assert_eq!(records, 0, "a merge snapshot with personal data survived");
    // The loser's address, moved by the merge, is tombstoned too.
    for email in [
        "ada@kestrel-robotics.example",
        "ada.e@kestrel-robotics.example",
    ] {
        assert!(
            privacy_refuses(&fx, email).await,
            "{email} is not tombstoned"
        );
    }
    assert_eq!(fx.count("person_email").await, 0);
    let dump = text(
        &fx,
        "SELECT to_jsonb(m) FROM crm.merge_record m UNION ALL SELECT to_jsonb(p) FROM crm.person p \
         UNION ALL SELECT to_jsonb(e) FROM crm.person_email e",
    )
    .await;
    assert!(!dump.contains("Ada"), "{dump}");
    assert!(!dump.contains("kestrel-robotics.example"), "{dump}");
}

/// Waits until `n` backends wait for a lock, so the next step runs while they do. A bounded
/// poll of the lock table, not a sleep to hope for an order.
async fn wait_for(fx: &Fx, n: i64) {
    for _ in 0..200 {
        if waiting(fx).await >= n {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Whether the erased-identifier register stops the address.
async fn privacy_refuses(fx: &Fx, email: &str) -> bool {
    fx.service
        .create_person(
            &fx.cx(pii_member(1)),
            cmd(json!({"full_name": "Again", "emails": [{"email": email}]})),
        )
        .await
        .is_err()
}

#[tokio::test]
async fn find_export_and_erase_cover_the_person_touch_row() {
    let fx = Fx::new().await;
    world(&fx).await;
    let person: Uuid = fx
        .scalar("SELECT id FROM crm.person WHERE number = 1")
        .await;
    sqlx::query(
        "INSERT INTO crm.person_touch (person_id, first_touch, last_touch, self_reported) \
         VALUES ($1, '{\"channel\":\"Direct\"}', NULL, 'heard from gliding friends')",
    )
    .bind(person)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let p = privacy(&fx);
    let cx = fx.system_cx();
    let found = p.find(&cx, &by_ref("P-1")).await.unwrap();
    assert_eq!(stores(&found, "person_touch"), 1);
    let bundle = p.export(&cx, &by_ref("P-1")).await.unwrap();
    assert!(
        serde_json::to_string(&bundle)
            .unwrap()
            .contains("gliding friends")
    );
    p.erase(&cx, &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    let rows: i64 = fx.scalar("SELECT count(*) FROM crm.person_touch").await;
    assert_eq!(rows, 0);
}

/// What the erasure of P-1 changes, in both stores: the CRM person's status and name, the
/// Directory person's status and name, the Directory's identifiers and assertions of the person,
/// and the CRM's erased-identifier ledger.
async fn erasure_state(fx: &Fx) -> (String, bool, String, bool, i64, i64, i64) {
    use sqlx::Row;
    let crm = sqlx::query("SELECT status, full_name FROM crm.person WHERE number = 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let dir = sqlx::query(
        "SELECT status, display_name FROM directory.person \
         WHERE id = (SELECT id FROM crm.person WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let of_person = "entity_id = (SELECT id FROM crm.person WHERE number = 1)";
    let identifiers: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM directory.identifier WHERE {of_person}"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let assertions: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM directory.identifier_assertion WHERE identifier_id IN \
         (SELECT id FROM directory.identifier WHERE {of_person})"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let tombstones: i64 = fx
        .scalar("SELECT count(*) FROM crm.erased_identifier")
        .await;
    (
        crm.get("status"),
        crm.get::<Option<String>, _>("full_name").is_some(),
        dir.get("status"),
        dir.get::<Option<String>, _>("display_name").is_some(),
        identifiers,
        assertions,
        tombstones,
    )
}

/// The state after an erasure: both persons erased, no values, no identifiers, no assertions of
/// the person in the Directory, and the ledger holding the two addresses' hashes.
fn erased_state() -> (String, bool, String, bool, i64, i64, i64) {
    ("erased".into(), false, "erased".into(), false, 0, 0, 2)
}

/// A deadlock in the Directory's mirror of an erasure (forced once) aborts the CRM transaction;
/// the whole erasure runs again and succeeds on the caller's first call (DR5c part 1, D3).
#[tokio::test]
async fn a_deadlock_in_the_erasure_mirror_reruns_the_whole_erasure() {
    let fx = Fx::new().await;
    world(&fx).await;
    let before = erasure_state(&fx).await;
    assert_eq!(before.0, "active");
    assert_eq!(before.2, "active");
    assert!(before.4 > 0, "the Directory holds the person's addresses");
    wrapt_testkit::faults::raise_once(fx.test.admin(), "directory.person", "40P01")
        .await
        .unwrap();
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(erasure_state(&fx).await, erased_state());
}

/// A non-transient error in the mirror stops the erasure at once: nothing is half erased, no
/// `mark_erased` runs on the aborted transaction, and the privacy job's retry completes it.
#[tokio::test]
async fn an_error_in_the_erasure_mirror_stops_the_erasure_and_its_retry_completes_it() {
    let (fx, calls) = Fx::recording().await;
    world(&fx).await;
    let before = erasure_state(&fx).await;
    wrapt_testkit::faults::raise_once(fx.test.admin(), "directory.person", "XX000")
        .await
        .unwrap();
    calls.clear();
    let first = privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await;
    assert!(first.is_err(), "the erasure answers the error: {first:?}");
    let seen = calls.all();
    assert!(
        seen.contains(&("upsert_person", true)),
        "the forced error reached the mirror's write: {seen:?}"
    );
    assert!(
        !seen.iter().any(|(method, _)| *method == "mark_erased"),
        "mark_erased ran on the aborted transaction: {seen:?}"
    );
    assert_eq!(erasure_state(&fx).await, before, "a half-erased person");
    // The privacy job's retry.
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(erasure_state(&fx).await, erased_state());
}

/// A fenced Directory still erases: `mark_erased` is exempt from the purge fence, and the
/// fenced writes before it leave the transaction usable (kept by D3).
#[tokio::test]
async fn a_fenced_directory_still_erases() {
    let (fx, calls) = Fx::recording().await;
    world(&fx).await;
    sqlx::query(
        "INSERT INTO directory.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO UPDATE SET purging_since = clock_timestamp()",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    calls.clear();
    privacy(&fx)
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    assert!(
        calls.all().contains(&("mark_erased", false)),
        "mark_erased ran: {:?}",
        calls.all()
    );
    let state = erasure_state(&fx).await;
    assert_eq!((state.0.as_str(), state.2.as_str()), ("erased", "erased"));
    assert_eq!((state.3, state.4, state.5), (false, 0, 0));
}
