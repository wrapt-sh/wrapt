//! Matching (CC4 F1, D9, ADR-0082): the resolver, `match_participants`, overrides, suggestions
//! and their routes' service calls.

use serde_json::json;
use sqlx::Row;
use wrapt_core::actor::AgentKind;
use wrapt_crm::matching::erased::key_hash;
use wrapt_crm_api::{CreatePolicy, CrmError, MatchRule, Matches, Relationship};

use crate::support::{Fx, cmd, member, user};

async fn company(fx: &Fx, name: &str, website: &str, deal: bool) {
    let mut body = json!({"name": name, "website": website});
    if deal {
        body["deal"] = json!({});
    }
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap();
}

fn request(meeting: &str, emails: &[&str]) -> wrapt_crm_api::MatchRequest {
    cmd(json!({
        "meeting_ref": meeting,
        "owner_id": user(2),
        "participants": emails.iter().map(|e| json!({"email": e})).collect::<Vec<_>>(),
    }))
}

async fn matched(fx: &Fx, meeting: &str, emails: &[&str]) -> Matches {
    fx.service
        .match_participants(&fx.cx(member(1)), request(meeting, emails))
        .await
        .unwrap()
}

async fn person_count(fx: &Fx) -> i64 {
    fx.count("person").await
}

#[tokio::test]
async fn resolve_company_follows_the_rules_in_order() {
    let fx = Fx::new().await;
    company(
        &fx,
        "Kestrel Robotics",
        "https://www.kestrel-robotics.example",
        true,
    )
    .await;
    company(
        &fx,
        "Northwind Logistics",
        "northwind-logistics.example",
        false,
    )
    .await;
    let cx = fx.cx(member(1));
    let resolve = |input: &'static str| {
        let (service, cx) = (fx.service.clone(), cx.clone());
        async move { service.resolve_company(&cx, input).await.unwrap() }
    };
    for (input, rule) in [
        ("jonas@gmail.com", MatchRule::FreeMail),
        ("someone@mailinator.com", MatchRule::Disposable),
        ("colleague@wrapt.example", MatchRule::Internal),
        ("room@resource.calendar.google.com", MatchRule::Ignored),
        ("zoom.us", MatchRule::Ignored),
        ("https://zoom.us/j/1", MatchRule::Ignored),
        ("kestrel-startup.example", MatchRule::UnknownBusinessDomain),
    ] {
        let r = resolve(input).await;
        assert_eq!((r.rule, r.company.is_none()), (rule, true), "{input}");
    }
    let exact = resolve("Jonas@Mail.Kestrel-Robotics.example").await;
    assert_eq!(exact.rule, MatchRule::DomainExact);
    assert_eq!(exact.company.unwrap().key, "C-1");
    assert_eq!(
        exact.relationship,
        Some(Relationship::Prospect),
        "an open deal"
    );
    let no_deal = resolve("northwind-logistics.example").await;
    assert_eq!(
        (no_deal.company.unwrap().key, no_deal.relationship),
        ("C-2".into(), None)
    );
    // A hand-made override beats the exact domain; "not a customer call" resolves to nothing.
    fx.service
        .set_override(&cx, cmd(json!({"subject_kind": "domain", "subject_key": "kestrel-robotics.example", "target": "C-2"})))
        .await
        .unwrap();
    let over = resolve("kestrel-robotics.example").await;
    assert_eq!(
        (over.rule, over.company.unwrap().key),
        (MatchRule::Override, "C-2".into())
    );
    fx.service
        .set_override(
            &cx,
            cmd(json!({"subject_kind": "email", "subject_key": "Boss@Kestrel-Robotics.example"})),
        )
        .await
        .unwrap();
    let none = resolve("boss@kestrel-robotics.example").await;
    assert_eq!(
        (none.rule, none.company.is_none()),
        (MatchRule::Override, true)
    );
    assert!(matches!(
        fx.service.resolve_company(&cx, "not a domain").await,
        Err(CrmError::Invalid(_))
    ));
}

#[tokio::test]
async fn resolve_person_finds_exact_then_normalised_and_creates_only_for_a_known_company() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    let cx = fx.cx(member(1));
    fx.service
        .create_person(
            &fx.cx(crate::support::pii_member(1)),
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}, {"email": "j.o.n.a.s@gmail.com"}]})),
        )
        .await
        .unwrap();
    let exact = fx
        .service
        .resolve_person(
            &cx,
            "Jonas@Kestrel-Robotics.example",
            None,
            CreatePolicy::Never,
        )
        .await
        .unwrap();
    assert_eq!(
        (exact.rule, exact.person.map(|p| p.key), exact.created),
        (MatchRule::EmailExact, Some("P-1".into()), false)
    );
    let tagged = fx
        .service
        .resolve_person(
            &cx,
            "jonas+demo@kestrel-robotics.example",
            None,
            CreatePolicy::Never,
        )
        .await
        .unwrap();
    assert_eq!(
        (tagged.rule, tagged.person.map(|p| p.key)),
        (MatchRule::EmailNormalised, Some("P-1".into()))
    );
    let dotted = fx
        .service
        .resolve_person(&cx, "jonas@gmail.com", None, CreatePolicy::Never)
        .await
        .unwrap();
    assert_eq!(
        (dotted.rule, dotted.person.map(|p| p.key)),
        (MatchRule::EmailNormalised, Some("P-1".into()))
    );
    // Never writes nothing, even for a known company.
    let looked = fx
        .service
        .resolve_person(
            &cx,
            "maya@kestrel-robotics.example",
            Some("Maya Example"),
            CreatePolicy::Never,
        )
        .await
        .unwrap();
    assert_eq!(
        (
            looked.person.is_none(),
            looked.created,
            looked.company.map(|c| c.key)
        ),
        (true, false, Some("C-1".into()))
    );
    assert_eq!(person_count(&fx).await, 1);
    // A known company: the person is created with the address and the affiliation.
    let made = fx
        .service
        .resolve_person(
            &cx,
            "maya@kestrel-robotics.example",
            Some("Maya Example"),
            CreatePolicy::IfCompanyKnown,
        )
        .await
        .unwrap();
    assert!(made.created);
    assert_eq!(
        (made.rule, made.person.unwrap().name),
        (MatchRule::Created, "Maya Example".into())
    );
    let again = fx
        .service
        .resolve_person(
            &cx,
            "maya@kestrel-robotics.example",
            None,
            CreatePolicy::IfCompanyKnown,
        )
        .await
        .unwrap();
    assert!(!again.created);
    assert_eq!(person_count(&fx).await, 2);
    let contacts: Vec<String> = sqlx::query_scalar(
        "SELECT p.full_name FROM crm.affiliation a JOIN crm.person p ON p.id = a.person_id ORDER BY p.number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(
        contacts.contains(&"Maya Example".to_owned()),
        "{contacts:?}"
    );
    // An unknown business domain and a free-mail address create nobody.
    for email in ["carol@unknown-startup.example", "carol@gmail.com"] {
        let r = fx
            .service
            .resolve_person(&cx, email, Some("Carol"), CreatePolicy::IfCompanyKnown)
            .await
            .unwrap();
        assert!(r.person.is_none() && !r.created, "{email}");
    }
    assert_eq!(person_count(&fx).await, 2);
    // A name from the address when the caller has none.
    let nameless = fx
        .service
        .resolve_person(
            &cx,
            "ola.nordmann@kestrel-robotics.example",
            None,
            CreatePolicy::IfCompanyKnown,
        )
        .await
        .unwrap();
    assert_eq!(nameless.person.unwrap().name, "Ola Nordmann");
}

#[tokio::test]
async fn an_affiliation_is_gained_but_never_ended() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    company(
        &fx,
        "Northwind Logistics",
        "northwind-logistics.example",
        false,
    )
    .await;
    let cx = fx.cx(crate::support::pii_member(1));
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd(json!({"person": {"full_name": "Jonas Example", "emails": [{"email": "jonas@northwind-logistics.example"}, {"email": "jonas@kestrel-robotics.example"}]}})),
        )
        .await
        .unwrap();
    let r = fx
        .service
        .resolve_person(
            &cx,
            "jonas@kestrel-robotics.example",
            None,
            CreatePolicy::IfCompanyKnown,
        )
        .await
        .unwrap();
    assert_eq!(r.company.unwrap().key, "C-1");
    let rows: Vec<(i64, bool)> = sqlx::query(
        "SELECT c.number, a.is_current FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id ORDER BY c.number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    assert_eq!(rows, [(1, true), (2, true)], "gained one, ended none");
    // Resolving at the other company does not touch the first affiliation either.
    fx.service
        .resolve_person(
            &cx,
            "jonas@northwind-logistics.example",
            None,
            CreatePolicy::IfCompanyKnown,
        )
        .await
        .unwrap();
    let current: i64 = fx
        .scalar("SELECT count(*) FROM crm.affiliation WHERE is_current")
        .await;
    assert_eq!(current, 2);
}

#[tokio::test]
async fn an_erased_address_is_never_recreated_whatever_its_spelling() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    let key: Vec<u8> = fx
        .scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
        .await;
    for match_key in ["jonas@kestrel-robotics.example", "jonas@gmail.com"] {
        sqlx::query("INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ($1, now())")
            .bind(key_hash(&key, match_key))
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    let cx = fx.cx(member(1));
    for email in [
        "jonas@kestrel-robotics.example",
        "JONAS+tag@Kestrel-Robotics.example",
        "j.o.n.a.s@googlemail.com",
    ] {
        let r = fx
            .service
            .resolve_person(&cx, email, Some("Jonas"), CreatePolicy::IfCompanyKnown)
            .await
            .unwrap();
        assert_eq!(
            (r.rule, r.person.is_none(), r.created),
            (MatchRule::Erased, true, false),
            "{email}"
        );
    }
    let m = matched(
        &fx,
        "M-1",
        &[
            "jonas+x@kestrel-robotics.example",
            "maya@kestrel-robotics.example",
        ],
    )
    .await;
    assert_eq!(m.persons.len(), 1, "only Maya");
    assert_eq!(person_count(&fx).await, 1);
    let rules: Vec<String> =
        sqlx::query_scalar("SELECT rule FROM crm.match_decision ORDER BY at, subject_key")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert!(rules.contains(&"erased".to_owned()), "{rules:?}");
}

#[tokio::test]
async fn match_participants_matches_creates_and_suggests() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", true).await;
    fx.service
        .create_person(
            &fx.cx(crate::support::pii_member(1)),
            cmd(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}]})),
        )
        .await
        .unwrap();
    let m = matched(
        &fx,
        "M-41",
        &[
            "jonas@kestrel-robotics.example",
            "maya@kestrel-robotics.example",
            "sam@gmail.com",
            "colleague@wrapt.example",
            "dana@unknown-startup.example",
            "eli@unknown-startup.example",
        ],
    )
    .await;
    let keys: Vec<&str> = m.persons.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(
        keys,
        ["P-1", "P-2"],
        "the known person and the one created for the known domain"
    );
    assert_eq!(m.companies.len(), 1);
    assert_eq!(
        (
            m.companies[0].company.key.as_str(),
            m.companies[0].participants,
            m.companies[0].has_open_deal
        ),
        ("C-1", 2, true)
    );
    assert_eq!(m.companies[0].relationship, Some(Relationship::Prospect));
    assert_eq!(m.primary_company.unwrap().key, "C-1");
    assert_eq!(m.suggestions.len(), 1);
    assert_eq!(
        (
            m.suggestions[0].domain.as_str(),
            m.suggestions[0].derived_name.as_str()
        ),
        ("unknown-startup.example", "Unknown Startup")
    );
    // One suggestion row and one Inbox item for the meeting owner, naming only the domain.
    let rows: i64 = fx
        .scalar("SELECT count(*) FROM crm.company_suggestion WHERE state = 'open'")
        .await;
    assert_eq!(rows, 1);
    let raised = fx.inbox.raised.lock().unwrap().clone();
    assert_eq!(raised.len(), 1);
    let item = &raised[0];
    assert_eq!(item.type_id, "crm.company_suggested");
    assert_eq!(item.recipients, vec![user(2)]);
    assert_eq!(
        item.dedupe_key.as_deref(),
        Some("domain:unknown-startup.example")
    );
    assert_eq!(item.source_ref.as_deref(), Some("M-41"));
    assert!(item.subject_ref.is_none());
    assert!(item.title.contains("unknown-startup.example"));
    assert!(
        !format!("{item:?}").contains("dana"),
        "no participant is named"
    );
    // The free-mail address and the colleague create nobody; every decision is recorded.
    assert_eq!(person_count(&fx).await, 2);
    let decisions: Vec<(String, String, String)> = sqlx::query(
        "SELECT subject_key, rule, caller_ref FROM crm.match_decision ORDER BY subject_key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect();
    let rule_of = |email: &str| decisions.iter().find(|d| d.0 == email).map(|d| d.1.clone());
    assert_eq!(
        rule_of("jonas@kestrel-robotics.example").as_deref(),
        Some("email_exact")
    );
    assert_eq!(
        rule_of("maya@kestrel-robotics.example").as_deref(),
        Some("created")
    );
    assert_eq!(rule_of("sam@gmail.com").as_deref(), Some("free_mail"));
    assert_eq!(
        rule_of("colleague@wrapt.example").as_deref(),
        Some("internal")
    );
    assert_eq!(
        rule_of("dana@unknown-startup.example").as_deref(),
        Some("unknown_business_domain")
    );
    assert!(decisions.iter().all(|d| d.2 == "M-41"));
}

#[tokio::test]
async fn a_retry_raises_the_suggestion_again_only_while_it_is_open() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    // The Inbox is down for the first call: the row stays open and the retry raises it.
    fx.inbox
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let first = matched(&fx, "M-7", &["dana@unknown-startup.example"]).await;
    assert_eq!(first.suggestions.len(), 1);
    assert!(fx.inbox.raised.lock().unwrap().is_empty());
    fx.inbox
        .fail
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let again = matched(&fx, "M-7", &["dana@unknown-startup.example"]).await;
    assert_eq!(again.suggestions.len(), 1, "still open");
    assert_eq!(fx.inbox.raised.lock().unwrap().len(), 1);
    let rows: i64 = fx
        .scalar("SELECT count(*) FROM crm.company_suggestion")
        .await;
    assert_eq!(rows, 1, "one row however many calls");
    let recipients: Vec<uuid::Uuid> = fx
        .scalar("SELECT recipients FROM crm.company_suggestion")
        .await;
    assert_eq!(recipients, vec![user(2).as_uuid()]);
    // Ignored for good: no suggestion, no raise.
    fx.service
        .ignore_suggestion(&fx.cx(member(2)), "unknown-startup.example")
        .await
        .unwrap();
    let before = fx.inbox.raised.lock().unwrap().len();
    let after = matched(&fx, "M-8", &["dana@unknown-startup.example"]).await;
    assert!(after.suggestions.is_empty());
    assert_eq!(fx.inbox.raised.lock().unwrap().len(), before);
    let _ = cx;
}

#[tokio::test]
async fn private_and_recruiting_meetings_match_nothing() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    for flags in [json!({"private": true}), json!({"recruiting": true})] {
        let req: wrapt_crm_api::MatchRequest = cmd(json!({
            "meeting_ref": "M-5", "owner_id": user(2), "flags": flags,
            "participants": [{"email": "maya@kestrel-robotics.example"}, {"email": "dana@unknown-startup.example"}],
        }));
        let m = fx
            .service
            .match_participants(&fx.cx(member(1)), req)
            .await
            .unwrap();
        assert!(m.persons.is_empty() && m.companies.is_empty() && m.suggestions.is_empty());
        assert!(m.primary_company.is_none());
    }
    assert_eq!(person_count(&fx).await, 0);
    let suggestions: i64 = fx
        .scalar("SELECT count(*) FROM crm.company_suggestion")
        .await;
    assert_eq!(suggestions, 0);
}

#[tokio::test]
async fn the_primary_company_has_most_participants_then_an_open_deal() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    company(
        &fx,
        "Northwind Logistics",
        "northwind-logistics.example",
        true,
    )
    .await;
    company(&fx, "Quillstack", "quillstack.example", false).await;
    // One each: the company with an open deal wins the tie.
    let m = matched(
        &fx,
        "M-1",
        &[
            "a@kestrel-robotics.example",
            "b@northwind-logistics.example",
        ],
    )
    .await;
    assert_eq!(m.primary_company.unwrap().key, "C-2");
    let order: Vec<&str> = m.companies.iter().map(|c| c.company.key.as_str()).collect();
    assert_eq!(order, ["C-2", "C-1"]);
    // More participants beat an open deal.
    let m = matched(
        &fx,
        "M-2",
        &[
            "a@kestrel-robotics.example",
            "c@kestrel-robotics.example",
            "b@northwind-logistics.example",
        ],
    )
    .await;
    assert_eq!(m.primary_company.unwrap().key, "C-1");
    // No deal anywhere: the older company.
    let m = matched(
        &fx,
        "M-3",
        &["z@quillstack.example", "a@kestrel-robotics.example"],
    )
    .await;
    assert_eq!(m.primary_company.unwrap().key, "C-1");
}

#[tokio::test]
async fn an_override_is_never_reverted_by_matching() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    company(
        &fx,
        "Northwind Logistics",
        "northwind-logistics.example",
        false,
    )
    .await;
    let cx = fx.cx(member(1));
    let o = fx
        .service
        .set_override(&cx, cmd(json!({"subject_kind": "domain", "subject_key": "Kestrel-Robotics.example", "target": "C-2"})))
        .await
        .unwrap();
    assert_eq!(
        (o.subject_key.as_str(), o.target.as_deref()),
        ("kestrel-robotics.example", Some("C-2"))
    );
    for round in 0..3 {
        let m = matched(&fx, &format!("M-{round}"), &["a@kestrel-robotics.example"]).await;
        assert_eq!(m.primary_company.unwrap().key, "C-2", "round {round}");
    }
    let rows: Vec<(String, Option<String>)> =
        sqlx::query("SELECT subject_key, target_ref FROM crm.match_override")
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
    assert_eq!(
        rows,
        [(
            "kestrel-robotics.example".to_owned(),
            Some("C-2".to_owned())
        )]
    );
    // A meeting override: "not a customer call" matches nothing; a company pins the meeting.
    fx.service
        .set_override(
            &cx,
            cmd(json!({"subject_kind": "meeting", "subject_key": "M-90"})),
        )
        .await
        .unwrap();
    let none = matched(&fx, "M-90", &["a@kestrel-robotics.example"]).await;
    assert!(none.companies.is_empty());
    fx.service
        .set_override(
            &cx,
            cmd(json!({"subject_kind": "meeting", "subject_key": "M-91", "target": "C-1"})),
        )
        .await
        .unwrap();
    let pinned = matched(&fx, "M-91", &["x@northwind-logistics.example"]).await;
    assert_eq!(pinned.primary_company.unwrap().key, "C-1");
    // Removing it restores the automatic answer; the second removal is NotFound.
    fx.service.remove_override(&cx, o.id).await.unwrap();
    let r = fx
        .service
        .resolve_company(&cx, "kestrel-robotics.example")
        .await
        .unwrap();
    assert_eq!(r.rule, MatchRule::DomainExact);
    assert!(matches!(
        fx.service.remove_override(&cx, o.id).await,
        Err(CrmError::NotFound)
    ));
    // Not for agents; bad subjects and targets are refused; an email is masked without the class.
    let agent = fx.agent_cx(AgentKind::Thread, true);
    assert!(matches!(
        fx.service
            .set_override(
                &agent,
                cmd(json!({"subject_kind": "domain", "subject_key": "x.example"}))
            )
            .await,
        Err(CrmError::Forbidden)
    ));
    for bad in [
        json!({"subject_kind": "email", "subject_key": "nope"}),
        json!({"subject_kind": "domain", "subject_key": "x.example", "target": "C-99"}),
        json!({"subject_kind": "meeting", "subject_key": "T-1"}),
    ] {
        assert!(matches!(
            fx.service.set_override(&cx, cmd(bad)).await,
            Err(CrmError::Invalid(_))
        ));
    }
    let masked = fx
        .service
        .set_override(
            &cx,
            cmd(json!({"subject_kind": "email", "subject_key": "jonas@kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    assert!(
        masked.subject_key.contains('\u{2022}'),
        "{}",
        masked.subject_key
    );
}

#[tokio::test]
async fn add_creates_the_company_its_people_and_the_deal_and_resolves_the_item() {
    let fx = Fx::new().await;
    matched(
        &fx,
        "M-41",
        &[
            "dana@unknown-startup.example",
            "eli@unknown-startup.example",
        ],
    )
    .await;
    // Only the meeting owner (or an administrator) can decide.
    assert!(matches!(
        fx.service
            .add_suggestion(&fx.cx(member(4)), "unknown-startup.example", cmd(json!({})))
            .await,
        Err(CrmError::NotFound)
    ));
    assert_eq!(
        fx.service
            .suggestions(&fx.cx(member(4)))
            .await
            .unwrap()
            .len(),
        0
    );
    let mine = fx.service.suggestions(&fx.cx(member(2))).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].first_caller_ref.as_deref(), Some("M-41"));
    let owner = fx.cx(member(2));
    let company = fx
        .service
        .add_suggestion(
            &owner,
            "unknown-startup.example",
            cmd(json!({"name": "Unknown Startup Inc", "create_deal": true})),
        )
        .await
        .unwrap();
    assert_eq!(company.name, "Unknown Startup Inc");
    assert_eq!(company.domains[0].domain, "unknown-startup.example");
    assert!(company.deal.is_some(), "the Inbound deal");
    assert_eq!(person_count(&fx).await, 2, "the people met there");
    let contacts: i64 = fx
        .scalar("SELECT count(*) FROM crm.affiliation WHERE is_current")
        .await;
    assert_eq!(contacts, 2);
    let state: String = fx.scalar("SELECT state FROM crm.company_suggestion").await;
    assert_eq!(state, "added");
    assert_eq!(
        fx.inbox.resolved.lock().unwrap().clone(),
        [(
            "crm.company_suggested".to_owned(),
            "domain:unknown-startup.example".to_owned()
        )]
    );
    // Decided once; the domain now matches the new company.
    assert!(matches!(
        fx.service
            .add_suggestion(&owner, "unknown-startup.example", cmd(json!({})))
            .await,
        Err(CrmError::NotFound)
    ));
    let m = matched(&fx, "M-42", &["dana@unknown-startup.example"]).await;
    assert_eq!(m.primary_company.unwrap().key, company.key);
    assert!(m.suggestions.is_empty());
}

#[tokio::test]
async fn ignore_adds_the_rule_and_resolves_the_item() {
    let fx = Fx::new().await;
    matched(&fx, "M-41", &["dana@unknown-startup.example"]).await;
    fx.service
        .ignore_suggestion(&fx.cx(member(2)), "unknown-startup.example")
        .await
        .unwrap();
    let kind: String = fx
        .scalar("SELECT kind FROM crm.domain_rule WHERE pattern = 'unknown-startup.example'")
        .await;
    assert_eq!(kind, "ignored");
    assert_eq!(
        fx.service
            .suggestions(&fx.cx(member(2)))
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(fx.inbox.resolved.lock().unwrap().len(), 1);
    let r = fx
        .service
        .resolve_company(&fx.cx(member(2)), "x@unknown-startup.example")
        .await
        .unwrap();
    assert_eq!(r.rule, MatchRule::Ignored);
}

#[tokio::test]
async fn the_calls_answer_disabled_while_the_module_is_off() {
    let fx = Fx::new().await;
    fx.gate(false).await;
    let cx = fx.cx(member(1));
    assert!(matches!(
        fx.service.resolve_company(&cx, "a.example").await,
        Err(CrmError::Disabled)
    ));
    assert!(matches!(
        fx.service
            .resolve_person(&cx, "a@b.example", None, CreatePolicy::Never)
            .await,
        Err(CrmError::Disabled)
    ));
    assert!(matches!(
        fx.service
            .match_participants(&cx, request("M-1", &["a@b.example"]))
            .await,
        Err(CrmError::Disabled)
    ));
    assert!(matches!(
        fx.service.suggestions(&cx).await,
        Err(CrmError::Disabled)
    ));
}

#[tokio::test]
async fn gdpr_email_resolution_needs_the_pii_class() {
    let fx = Fx::new().await;
    company(&fx, "Kestrel Robotics", "kestrel-robotics.example", false).await;
    let plain = fx.cx(member(1));
    assert!(matches!(
        fx.service
            .resolve(&plain, Some("a@kestrel-robotics.example"), None)
            .await,
        Err(CrmError::Forbidden)
    ));
    let by_domain = fx
        .service
        .resolve(&plain, None, Some("kestrel-robotics.example"))
        .await
        .unwrap();
    assert_eq!(by_domain.company.unwrap().key, "C-1");
    assert!(matches!(
        fx.service.resolve(&plain, None, None).await,
        Err(CrmError::Invalid(_))
    ));
    let pii = fx.cx(crate::support::pii_member(1));
    let by_email = fx
        .service
        .resolve(&pii, Some("a@kestrel-robotics.example"), None)
        .await
        .unwrap();
    assert_eq!(
        (by_email.company.unwrap().key, by_email.rule),
        ("C-1".into(), MatchRule::DomainExact)
    );
}
