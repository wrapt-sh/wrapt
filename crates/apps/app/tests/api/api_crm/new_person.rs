//! Adding a person by hand (CRM "New person"): standalone through `people_create`, and as a
//! contact of a company through `companies_contacts_add`, which creates the person and the
//! affiliation in one call. Both answer a duplicate email as the API does.
use super::fixture::World;
use crate::support::MAYA;
use serde_json::json;
use wrapt_core::principal::DataClass;
use wrapt_identity::GrantTarget;

const PEOPLE: &str = "/api/v1/people";
const CONTACTS: &str = "/api/v1/companies/{key}/contacts";

/// Emails are personal data: writing one needs `dc:crm.pii` (ADR-0019).
async fn grant_pii(w: &World) {
    let admin = w.cx(MAYA);
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(MAYA),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_email_without_the_pii_class_is_refused_and_a_name_alone_is_not() {
    let w = World::new().await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            PEOPLE,
            PEOPLE,
            Some(json!({"full_name": "Mara Example", "emails": [{"email": "mara@kestrel-robotics.example"}]})),
        )
        .await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            PEOPLE,
            PEOPLE,
            Some(json!({"full_name": "Mara Example"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
}

#[tokio::test]
async fn a_person_is_created_by_hand_with_or_without_an_email() {
    let w = World::new().await;
    grant_pii(&w).await;
    let (s, p) = w
        .call(
            &w.maya,
            "POST",
            PEOPLE,
            PEOPLE,
            Some(json!({"full_name": "Mara Example", "emails": [{"email": "mara@kestrel-robotics.example", "primary": true}]})),
        )
        .await;
    assert_eq!(s, 201, "{p}");
    let (s, q) = w
        .call(
            &w.maya,
            "POST",
            PEOPLE,
            PEOPLE,
            Some(json!({"full_name": "Nameless Email"})),
        )
        .await;
    assert_eq!(s, 201, "{q}");
    let (s, list) = w.get(&w.maya, PEOPLE, PEOPLE).await;
    assert_eq!(s, 200, "{list}");
    let names: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().or(i["full_name"].as_str()).unwrap_or(""))
        .collect();
    assert!(names.contains(&"Mara Example"), "{list}");
    assert!(names.contains(&"Nameless Email"), "{list}");
}

#[tokio::test]
async fn a_company_contact_creates_the_person_and_the_link_in_one_call() {
    let w = World::new().await;
    grant_pii(&w).await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            CONTACTS,
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": {"full_name": "Mara Example", "emails": [{"email": "mara@kestrel-robotics.example", "primary": true}]}})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(s, 200, "{c}");
    assert_eq!(c["contacts"].as_array().unwrap().len(), 1, "{c}");
    // The person lives in the company's project.
    let same: bool = sqlx::query_scalar(
        "SELECT (SELECT project_id FROM crm.person LIMIT 1) IS NOT DISTINCT FROM (SELECT project_id FROM crm.company LIMIT 1)",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert!(same);
}

#[tokio::test]
async fn a_duplicate_email_conflicts_on_both_routes_and_names_the_holder() {
    let w = World::new().await;
    grant_pii(&w).await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let body = json!({"full_name": "Mara Example", "emails": [{"email": "mara@kestrel-robotics.example", "primary": true}]});
    let (s, first) = w
        .call(&w.maya, "POST", PEOPLE, PEOPLE, Some(body.clone()))
        .await;
    assert_eq!(s, 201, "{first}");
    let (s, dup) = w
        .call(&w.maya, "POST", PEOPLE, PEOPLE, Some(body.clone()))
        .await;
    assert_eq!(s, 409, "{dup}");
    assert_eq!(dup["existing"], "P-1", "{dup}");
    let (s, dup) = w
        .call(
            &w.maya,
            "POST",
            CONTACTS,
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": body})),
        )
        .await;
    assert_eq!(s, 409, "{dup}");
    assert_eq!(dup["existing"], "P-1", "{dup}");
}
