//! The CRM and what only a creation source made (ADR-0126 sections 5 and 6): the CRM neither
//! shows nor adopts such a record. When one of its own rules or a person creates it after all,
//! it is the same record with the same key. Needs `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use serde_json::{Value, json};
use wrapt_core::time::Clock;
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, EnsureOrganization, EnsurePerson, OrganizationLink,
    SourceArrival,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::sources::{Admin, held, made_of, serve, told};
use crate::support::{TestApp, app_with, load_fixture_people, sync_jobs};

const VISITORS: &str = "web-analytics.identified_visitors";
const PAYING: &str = "revenue.paying_customers";

struct W {
    t: TestApp,
    admin: Admin,
    cx: wrapt_core::Ctx,
}

async fn world() -> W {
    let t = app_with(Vec::new()).await;
    sync_jobs(&t).await;
    load_fixture_people(&t).await;
    let cx = wrapt_core::Ctx::system("sources.tests", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    serve(&t).await;
    // Maya sees the CRM's addresses, as its users do.
    let grant = crate::support::session_cx(
        &t,
        crate::support::MAYA,
        wrapt_core::principal::Role::Admin,
        0,
    );
    t.app
        .platform
        .identity
        .grant_data_class(
            &grant,
            wrapt_identity::GrantTarget::User(crate::support::MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "test grant",
            None,
        )
        .await
        .unwrap();
    let admin = Admin::new(&t).await;
    admin.switch(VISITORS, true).await;
    admin.switch(PAYING, true).await;
    W { t, admin, cx }
}

impl W {
    /// Makes the person of a visitor as Web does; returns the key.
    async fn visitor(&self, email: &str) -> String {
        let p = &self.t.app.platform;
        let writer = wrapt_app::modules::directory::writer_for(p, "web-analytics");
        let mut tx = wrapt_db::Tx::begin(self.t.test.db(), wrapt_web::SCHEMA, &self.cx)
            .await
            .unwrap();
        let done = writer
            .ensure_person(
                &mut tx,
                &EnsurePerson {
                    project: DEFAULT_PROJECT_ID,
                    email: email.to_owned(),
                    display_name: Some("Visitor Example".to_owned()),
                    policy: CreationPolicy::IfSourceEnabled {
                        source: VISITORS.to_owned(),
                        arrival: SourceArrival::At(self.t.clock.now()),
                        evidence: json!({"site": "acme"}),
                    },
                    method: AssertionMethod::EmailExact,
                    organization: OrganizationLink::ByDomain,
                },
            )
            .await
            .unwrap()
            .person
            .unwrap();
        tx.commit().await.unwrap();
        assert!(done.created);
        format!("P-{}", done.number)
    }

    /// Makes the organization of a paying customer as Revenue does; returns the key.
    async fn payer(&self, domain: &str) -> String {
        let p = &self.t.app.platform;
        let writer = wrapt_app::modules::directory::writer_for(p, "revenue");
        let mut tx = wrapt_db::Tx::begin(self.t.test.db(), wrapt_revenue::SCHEMA, &self.cx)
            .await
            .unwrap();
        let done = writer
            .ensure_organization(
                &mut tx,
                &EnsureOrganization {
                    project: DEFAULT_PROJECT_ID,
                    hint: domain.to_owned(),
                    name: "Payer Example".to_owned(),
                    source: PAYING.to_owned(),
                    arrival: SourceArrival::At(self.t.clock.now()),
                    evidence: json!({}),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(done.created);
        format!("C-{}", done.organization.unwrap().number)
    }

    async fn call(&self, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
        let (status, body) = self.admin.call(verb, uri, body, None).await;
        assert_eq!(status, want, "{verb} {uri}: {body}");
        body
    }

    /// Everything the CRM does about what others created.
    async fn adopts(&self) {
        let p = &self.t.app.platform;
        for _ in 0..2 {
            wrapt_testkit::events::drain(&p.events, self.t.test.db())
                .await
                .unwrap();
            wrapt_testkit::jobs::drain_until_idle(
                &self.t.app.jobs,
                self.t.test.db(),
                wrapt_testkit::jobs::DrainOptions::new(),
            )
            .await
            .unwrap();
        }
        wrapt_app::modules::crm::directory_adopt(p)
            .run(&self.cx, 0)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_crm_neither_shows_nor_adopts_what_a_source_made() {
    let w = world().await;
    let person = w.visitor("vic@visitor.example").await;
    let company = w.payer("payer.example").await;
    w.adopts().await;
    w.adopts().await;
    assert_eq!(
        made_of(&w.t).await,
        ["payer.example", "vic@visitor.example"]
    );
    w.call("GET", &format!("/api/v1/people/{person}"), None, 404)
        .await;
    w.call("GET", &format!("/api/v1/companies/{company}"), None, 404)
        .await;
    for uri in [
        "/api/v1/people",
        "/api/v1/companies",
        "/api/v1/search?q=Visitor",
        "/api/v1/search?q=Payer",
    ] {
        let shown = w.call("GET", uri, None, 200).await.to_string();
        assert!(
            !shown.contains("Visitor Example") && !shown.contains("Payer Example"),
            "{uri}: {shown}"
        );
    }
    let drift = wrapt_app::modules::directory::drift_checker(&w.t.app.platform)
        .check(&w.cx, wrapt_directory::DriftMode::Full)
        .await
        .unwrap();
    assert_eq!(drift.drift, 0, "it is no difference from the CRM");
}

#[tokio::test]
async fn what_the_crm_creates_is_the_record_a_source_made() {
    let w = world().await;
    let person = w.visitor("vic@visitor.example").await;
    let company = w.payer("payer.example").await;
    let before = held(&w.t).await;
    let body = json!({"full_name": "Vic Visitor", "emails": [{"email": "Vic@Visitor.example"}]});
    let created = w.call("POST", "/api/v1/people", Some(body), 201).await;
    assert_eq!(created["key"], person.as_str());
    let body = json!({"name": "Payer Works", "domains": ["payer.example"]});
    let created = w.call("POST", "/api/v1/companies", Some(body), 201).await;
    assert_eq!(created["key"], company.as_str());
    assert_eq!(held(&w.t).await, before, "no second record");
    assert!(made_of(&w.t).await.is_empty());
    let people = w.call("GET", "/api/v1/people", None, 200).await.to_string();
    assert!(people.contains("Vic Visitor"), "{people}");
    w.adopts().await;
    let shown = w
        .call("GET", &format!("/api/v1/companies/{company}"), None, 200)
        .await;
    assert_eq!(shown["name"], "Payer Works");
}

/// A form creates a person whatever is switched on: the visitor becomes that person.
#[tokio::test]
async fn a_form_lead_is_the_person_a_source_made() {
    let w = world().await;
    let person = w.visitor("lea@reader.example").await;
    let before = held(&w.t).await;
    let deps = wrapt_app::modules::web::deps(&w.t.app.platform);
    let lead = wrapt_crm_api::VisitorIdentified {
        event_id: uuid::Uuid::from_u128(7),
        namespace: "acme".to_owned(),
        email: "lea@reader.example".to_owned(),
        name: Some("Lea Reader".to_owned()),
        via: wrapt_crm_api::IntakeVia::Form,
        company_hint: None,
        first_touch: None,
        last_touch: None,
        self_reported: None,
    };
    wrapt_web::hand_visitor_over(&deps, &w.cx, lead, None)
        .await
        .unwrap();
    assert_eq!(held(&w.t).await, before);
    assert!(made_of(&w.t).await.is_empty());
    w.call("GET", &format!("/api/v1/people/{person}"), None, 200)
        .await;
}

/// An address or a domain that such a record holds cannot go to another one. The refusal names
/// the record, and from then on the CRM shows it, so it can be opened or merged.
#[tokio::test]
async fn a_refusal_names_the_record_a_source_made() {
    let w = world().await;
    let person = w.visitor("vic@visitor.example").await;
    let company = w.payer("payer.example").await;
    let body = json!({"full_name": "Tess Taken", "emails": [{"email": "tess@taken.example"}]});
    let tess = w.call("POST", "/api/v1/people", Some(body), 201).await;
    let body = json!({"name": "Taken Works", "domains": ["taken.example"]});
    let taken = w.call("POST", "/api/v1/companies", Some(body), 201).await;

    let uri = format!("/api/v1/people/{}", tess["key"].as_str().unwrap());
    let (status, refused) = w
        .admin
        .call(
            "PATCH",
            &uri,
            Some(json!({"emails": [
                {"email": "tess@taken.example"}, {"email": "vic@visitor.example"}
            ]})),
            tess["version"].as_i64(),
        )
        .await;
    assert_eq!(status, 409, "{refused}");
    assert!(refused.to_string().contains(&person), "{refused}");
    w.call("GET", &format!("/api/v1/people/{person}"), None, 200)
        .await;

    let uri = format!(
        "/api/v1/companies/{}/domains",
        taken["key"].as_str().unwrap()
    );
    let body = json!({"domain": "payer.example"});
    let refused = w.call("POST", &uri, Some(body), 409).await;
    assert!(refused.to_string().contains(&company), "{refused}");
    w.call("GET", &format!("/api/v1/companies/{company}"), None, 200)
        .await;
}

/// A meeting's match, a sign-up's rule and a suggestion do not know such a company; adding the
/// suggested one gives the same record.
#[tokio::test]
async fn a_suggested_company_is_the_one_a_source_made() {
    let w = world().await;
    let company = w.payer("payer.example").await;
    let crm = wrapt_app::modules::crm::service(&w.t.app.platform);
    let answer = crm.resolve_company(&w.cx, "payer.example").await.unwrap();
    assert_eq!(
        (answer.company, answer.rule),
        (None, wrapt_crm_api::MatchRule::UnknownBusinessDomain)
    );
    let request: wrapt_crm_api::MatchRequest = serde_json::from_value(json!({
        "meeting_ref": "M-9001", "owner_id": crate::support::MAYA,
        "participants": [{"email": "pay@payer.example", "display_name": "Pay Example"}],
        "flags": {"private": false, "recruiting": false}
    }))
    .unwrap();
    let matched = crm.match_participants(&w.cx, request).await.unwrap();
    assert!(matched.companies.is_empty() && matched.persons.is_empty());
    assert_eq!(matched.suggestions[0].domain, "payer.example");
    let added = w
        .call(
            "POST",
            "/api/v1/crm/suggestions/payer.example:add",
            Some(json!({})),
            201,
        )
        .await;
    assert_eq!(added["key"], company.as_str(), "{added}");
    assert!(made_of(&w.t).await.is_empty());
}

impl W {
    /// Ends what the visitors source wrote about the address; returns how many statements ended.
    async fn ends(&self, email: &str) -> u64 {
        let p = &self.t.app.platform;
        let writer = wrapt_app::modules::directory::writer_for(p, "web-analytics");
        let mut tx = wrapt_db::Tx::begin(self.t.test.db(), wrapt_web::SCHEMA, &self.cx)
            .await
            .unwrap();
        let ids: Vec<uuid::Uuid> = writer
            .source_statements_after(&mut tx, None, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|s| s.address == email)
            .map(|s| s.id)
            .collect();
        let ended = writer.end_source_statements(&mut tx, &ids).await.unwrap();
        tx.commit().await.unwrap();
        ended
    }

    async fn person(&self, key: &str) -> uuid::Uuid {
        let number: i64 = key.trim_start_matches("P-").parse().unwrap();
        sqlx::query_scalar("SELECT id FROM directory.person WHERE number = $1")
            .bind(number)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn sources(&self, person: uuid::Uuid) -> Vec<String> {
        sqlx::query_scalar("SELECT sources FROM directory.person WHERE id = $1")
            .bind(person)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }
}

/// A merge keeps copies of an address: its end takes them all, whichever of the two people it
/// came from, and the undo of the merge brings neither the address nor the plugin back.
#[tokio::test]
async fn an_ended_address_does_not_come_back_with_the_undo_of_a_merge() {
    let w = world().await;
    let admin = super::merge::session(&w.t, wrapt_core::principal::Role::Admin, None);
    let merges = wrapt_app::modules::directory::merges(&w.t.app.platform);
    for (from, into, over) in [
        (
            "ada@merged.example",
            "eli@merged.example",
            "ada@merged.example",
        ),
        (
            "kim@merged.example",
            "lou@merged.example",
            "lou@merged.example",
        ),
    ] {
        let loser = w.visitor(from).await;
        let loser = w.person(&loser).await;
        let survivor = w.visitor(into).await;
        let survivor = w.person(&survivor).await;
        let merge = merges
            .merge_person_with(
                &admin,
                loser,
                survivor,
                &wrapt_directory_api::MergeChoices::default(),
            )
            .await
            .unwrap();
        assert!(w.ends(over).await > 0);
        assert!(told(&w.t, over).await.is_empty(), "{over}");
        let kept: serde_json::Value = sqlx::query_scalar(
            "SELECT jsonb_build_array(snapshot, moved, choices) FROM directory.merge_record \
             WHERE id = $1",
        )
        .bind(merge.merge_record)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert!(!kept.to_string().contains(over), "{kept}");
        let other = if over == from { into } else { from };
        assert!(kept.to_string().contains(other));
        assert_eq!(w.sources(survivor).await, ["web-analytics"]);

        merges.unmerge(&admin, merge.merge_record).await.unwrap();
        assert!(told(&w.t, over).await.is_empty());
        let (gone, stays) = if over == from {
            (loser, survivor)
        } else {
            (survivor, loser)
        };
        assert!(w.sources(gone).await.is_empty(), "{over}");
        assert_eq!(w.sources(stays).await, ["web-analytics"]);
        assert!(!told(&w.t, other).await.is_empty());
        assert!(w.ends(other).await > 0);
        assert!(told(&w.t, other).await.is_empty(), "{other}");
    }
}
