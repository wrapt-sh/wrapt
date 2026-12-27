//! The company, deal, person and pipeline routes through the composed application (CC4 B2, B4).
use super::fixture::World;
use crate::support::TOM;
use serde_json::{Value, json};
use wrapt_core::principal::DataClass;
use wrapt_identity::GrantTarget;

const COMPANIES: &str = "/api/v1/companies";
const COMPANY: &str = "/api/v1/companies/{key}";

#[tokio::test]
async fn every_company_deal_person_and_pipeline_route_validates_its_responses() {
    let w = World::new().await;
    let m = &w.maya;
    // Company with its deal, domains and contacts.
    let r = w
        .send(
            m,
            "POST",
            COMPANIES,
            COMPANIES,
            &[],
            Some(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example", "deal": {}})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("location"), Some("/api/v1/companies/C-1"));
    assert_eq!(r.header("etag"), Some("\"1\""));
    assert_eq!(r.body["key"], "C-1");
    assert_eq!(r.body["deal"]["key"], "D-1");
    let (s, b) = w
        .call(m, "GET", COMPANY, "/api/v1/companies/C-1", None)
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "PATCH",
            COMPANY,
            "/api/v1/companies/C-1",
            Some(json!({"source": "Conference", "custom": {"seats": 30}})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["version"], 2);
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/companies/{key}/domains",
            "/api/v1/companies/C-1/domains",
            Some(json!({"domain": "kestrel.example"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "DELETE",
            "/api/v1/companies/{key}/domains/{domain}",
            "/api/v1/companies/C-1/domains/kestrel.example",
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            Some(json!({"full_name": "Mara Example"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["key"], "P-1");
    let (s, b) = w
        .call(m, "GET", "/api/v1/people/{key}", "/api/v1/people/P-1", None)
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "PATCH",
            "/api/v1/people/{key}",
            "/api/v1/people/P-1",
            Some(json!({"full_name": "Mara B. Example"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/companies/{key}/contacts",
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": "P-1", "title": "QA lead", "is_primary_contact": true})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["person"]["key"], "P-1");
    let (s, b) = w
        .call(
            m,
            "PATCH",
            "/api/v1/companies/{key}/contacts/{person}",
            "/api/v1/companies/C-1/contacts/P-1",
            Some(json!({"title": "Head of QA"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, _) = w
        .call(
            m,
            "DELETE",
            "/api/v1/companies/{key}/contacts/{person}",
            "/api/v1/companies/C-1/contacts/P-1",
            None,
        )
        .await;
    assert_eq!(s, 204);
    // Deals.
    let (s, b) = w
        .call(m, "GET", "/api/v1/deals/{key}", "/api/v1/deals/D-1", None)
        .await;
    assert_eq!(s, 200, "{b}");
    // No price and no typed value: nothing is computed from the 30 seats (ADR-0111 CP3c).
    assert_eq!(b["value_cents"], Value::Null, "{b}");
    let (s, b) = w
        .call(
            m,
            "PATCH",
            "/api/v1/deals/{key}",
            "/api/v1/deals/D-1",
            Some(json!({"value_cents": 180_000})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["value_cents"], 180_000);
    assert_eq!(b["value_is_manual"], true);
    let (s, b) = w
        .call(
            m,
            "PATCH",
            "/api/v1/deals/{key}",
            "/api/v1/deals/D-1",
            Some(json!({"stage": "contacted", "custom": {"pilot_start": "2026-11-02"}})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/deals/{key}:move",
            "/api/v1/deals/D-1:move",
            Some(json!({"stage": "demo"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "lost", "reason": "No budget"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["status"], "lost");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/deals/{key}:reopen",
            "/api/v1/deals/D-1:reopen",
            Some(json!({"stage": "demo"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["status"], "open");
    let (s, _) = w
        .call(
            m,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(s, 200);
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/deals",
            "/api/v1/deals",
            Some(json!({"company": "C-1", "stage": "pilot"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["key"], "D-2");
    // Pipelines, stages and fields.
    let (s, b) = w
        .call(
            m,
            "GET",
            "/api/v1/crm/pipelines",
            "/api/v1/crm/pipelines",
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b[0]["slug"], "sales");
    let (s, b) = w
        .call(
            m,
            "GET",
            "/api/v1/crm/pipelines/{slug}",
            "/api/v1/crm/pipelines/sales",
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "PATCH",
            "/api/v1/crm/pipelines/{slug}/stages/{key}",
            "/api/v1/crm/pipelines/sales/stages/demo",
            Some(json!({"name": "Product demo"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "PATCH",
            "/api/v1/crm/pipelines/{slug}",
            "/api/v1/crm/pipelines/sales",
            Some(json!({"lead_user_id": TOM, "lost_reasons": ["No budget"]})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            m,
            "GET",
            "/api/v1/crm/fields",
            "/api/v1/crm/fields?entity=company",
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b.as_array().unwrap().len(), 8);
    // Delete and restore.
    let (s, _) = w
        .call(m, "DELETE", COMPANY, "/api/v1/companies/C-1", None)
        .await;
    assert_eq!(s, 204);
    let (s, b) = w
        .call(m, "GET", COMPANY, "/api/v1/companies/C-1", None)
        .await;
    assert_eq!(s, 404, "{b}");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/companies/{key}:restore",
            "/api/v1/companies/C-1:restore",
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["deals"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_stale_if_match_is_412_with_the_current_entity_and_a_current_one_updates() {
    let w = World::new().await;
    let r = w
        .send(
            &w.maya,
            "POST",
            COMPANIES,
            COMPANIES,
            &[],
            Some(json!({"name": "Tessellate AI"})),
        )
        .await;
    assert_eq!(r.status, 201);
    let ok = w
        .send(
            &w.maya,
            "PATCH",
            COMPANY,
            "/api/v1/companies/C-1",
            &[("if-match", "\"1\"")],
            Some(json!({"source": "Web"})),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.header("etag"), Some("\"2\""));
    let stale = w
        .send(
            &w.tom,
            "PATCH",
            COMPANY,
            "/api/v1/companies/C-1",
            &[("if-match", "\"1\"")],
            Some(json!({"source": "Mail"})),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["code"], "version_conflict");
    assert_eq!(stale.body["current_version"], 2);
    assert_eq!(stale.body["current"]["key"], "C-1");
    assert_eq!(stale.body["current"]["source"], "Web");
    // The same through deals and people.
    let d = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals",
            "/api/v1/deals",
            &[],
            Some(json!({"company": "C-1"})),
        )
        .await;
    assert_eq!(d.status, 201);
    let stale = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            &[("if-match", "\"9\"")],
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current"]["key"], "D-1");
}

#[tokio::test]
async fn a_keyed_create_replays_once_and_conflicts_name_the_holder() {
    let w = World::new().await;
    let first = w
        .send(
            &w.maya,
            "POST",
            COMPANIES,
            COMPANIES,
            &[("idempotency-key", "create-kestrel-1")],
            Some(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await;
    assert_eq!(first.status, 201, "{}", first.body);
    let again = w
        .send(
            &w.maya,
            "POST",
            COMPANIES,
            COMPANIES,
            &[("idempotency-key", "create-kestrel-1")],
            Some(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await;
    assert_eq!(again.status, 201, "{}", again.body);
    assert_eq!(again.header("idempotent-replayed"), Some("true"));
    assert_eq!(again.body["id"], first.body["id"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.company")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    // A different key creating the same domain is a conflict that names the holder.
    let dup = w
        .send(
            &w.tom,
            "POST",
            COMPANIES,
            COMPANIES,
            &[("idempotency-key", "create-kestrel-2")],
            Some(json!({"name": "Kestrel again", "domains": ["kestrel-robotics.example"]})),
        )
        .await;
    assert_eq!(dup.status, 409, "{}", dup.body);
    assert_eq!(dup.body["code"], "conflict");
    assert_eq!(dup.body["existing"], "C-1");
    // A second open deal names the first.
    let deal = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals",
            "/api/v1/deals",
            &[],
            Some(json!({"company": "C-1"})),
        )
        .await;
    assert_eq!(deal.status, 201);
    let second = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals",
            "/api/v1/deals",
            &[],
            Some(json!({"company": "C-1"})),
        )
        .await;
    assert_eq!(second.status, 409, "{}", second.body);
    assert_eq!(second.body["existing"], "D-1");
    // Reopen with another open deal names it, too.
    let closed = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            &[],
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(closed.status, 200);
    let newer = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals",
            "/api/v1/deals",
            &[],
            Some(json!({"company": "C-1"})),
        )
        .await;
    assert_eq!(newer.body["key"], "D-2");
    let reopen = w
        .send(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:reopen",
            "/api/v1/deals/D-1:reopen",
            &[],
            Some(json!({"stage": "demo"})),
        )
        .await;
    assert_eq!(reopen.status, 409, "{}", reopen.body);
    assert_eq!(reopen.body["existing"], "D-2");
    // Validation failures carry pointers.
    let bad = w
        .send(
            &w.maya,
            "POST",
            COMPANIES,
            COMPANIES,
            &[],
            Some(json!({"name": "X", "website": "ftp://x.example"})),
        )
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    assert_eq!(bad.body["errors"][0]["pointer"], "/website");
    let unknown = w
        .send(
            &w.maya,
            "POST",
            COMPANIES,
            COMPANIES,
            &[],
            Some(json!({"name": "X", "nonsense": 1})),
        )
        .await;
    assert_eq!(unknown.status, 400, "{}", unknown.body);
}

#[tokio::test]
async fn contact_details_are_masked_over_http_until_the_class_is_granted() {
    let w = World::new().await;
    let m = &w.maya;
    // Maya has no class: she can create the structure but not write details.
    let (s, b) = w
        .call(m, "POST", "/api/v1/people", "/api/v1/people", Some(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}]})))
        .await;
    assert_eq!(s, 403, "{b}");
    let admin = w.cx(crate::support::MAYA);
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(crate::support::MAYA),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let (s, b) = w
        .call(m, "POST", "/api/v1/people", "/api/v1/people", Some(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@kestrel-robotics.example"}], "phone": "+1 555 010 4242"})))
        .await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["emails"][0]["email"], "jonas@kestrel-robotics.example");
    assert_eq!(b["pii_masked"], false);
    let (s, b) = w
        .call(
            m,
            "POST",
            COMPANIES,
            COMPANIES,
            Some(json!({"name": "Kestrel Robotics"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .call(
            m,
            "POST",
            "/api/v1/companies/{key}/contacts",
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": "P-1"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    // Tom holds no class: everything he reads is masked.
    for (template, uri) in [
        ("/api/v1/people/{key}", "/api/v1/people/P-1"),
        (COMPANY, "/api/v1/companies/C-1"),
    ] {
        let (s, b) = w.call(&w.tom, "GET", template, uri, None).await;
        assert_eq!(s, 200, "{b}");
        let text = b.to_string();
        assert!(!text.contains("jonas@"), "{text}");
        assert!(!text.contains("010 4242"), "{text}");
    }
    let (_, person) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/people/{key}",
            "/api/v1/people/P-1",
            None,
        )
        .await;
    assert_eq!(
        person["emails"][0]["email"],
        "j\u{2022}\u{2022}\u{2022}@kestrel-robotics.example"
    );
    assert_eq!(person["phone"], "\u{2022}\u{2022}\u{2022}42");
    assert_eq!(person["linkedin_url"], Value::Null);
    assert_eq!(person["pii_masked"], true);
    let (s, b) = w
        .call(
            &w.tom,
            "PATCH",
            "/api/v1/people/{key}",
            "/api/v1/people/P-1",
            Some(json!({"phone": "555 0101"})),
        )
        .await;
    assert_eq!(s, 403, "{b}");
    // After the grant Tom sees the values.
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(TOM),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let (_, person) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/people/{key}",
            "/api/v1/people/P-1",
            None,
        )
        .await;
    assert_eq!(
        person["emails"][0]["email"],
        "jonas@kestrel-robotics.example"
    );
    assert_eq!(person["pii_masked"], false);
    // No event or activity carries a value.
    w.drain().await;
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type LIKE 'crm.%' AND (payload::text LIKE '%jonas@%' OR payload::text LIKE '%010 4242%' OR facets::text LIKE '%jonas@%')",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn while_the_module_is_off_every_crm_route_is_503() {
    let w = World::new().await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            COMPANIES,
            COMPANIES,
            Some(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/admin/settings/{key}",
            "/api/v1/admin/settings/crm.enabled",
            Some(json!({"value": {"all": false}})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.t.app.platform.settings.load().await.unwrap();
    for (method, template, uri, body) in [
        ("GET", COMPANY, "/api/v1/companies/C-1", None),
        (
            "POST",
            COMPANIES,
            "/api/v1/companies",
            Some(json!({"name": "Nope"})),
        ),
        (
            "PATCH",
            COMPANY,
            "/api/v1/companies/C-1",
            Some(json!({"source": "x"})),
        ),
        ("GET", "/api/v1/deals/{key}", "/api/v1/deals/D-1", None),
        (
            "POST",
            "/api/v1/deals/{key}:move",
            "/api/v1/deals/D-1:move",
            Some(json!({"stage": "demo"})),
        ),
        ("GET", "/api/v1/people/{key}", "/api/v1/people/P-1", None),
        (
            "GET",
            "/api/v1/crm/pipelines",
            "/api/v1/crm/pipelines",
            None,
        ),
        ("GET", "/api/v1/crm/fields", "/api/v1/crm/fields", None),
    ] {
        let (s, b) = w.call(&w.tom, method, template, uri, body).await;
        assert_eq!(s, 503, "{method} {uri}: {b}");
        assert_eq!(b["code"], "service_unavailable");
    }
}
