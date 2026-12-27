//! CRM documents through the composed app (CC4 D14): a company, a deal and a person are indexed
//! after their events, the email is found only by holders of `dc:crm.pii`, and removal drops the
//! documents.
use super::fixture::World;
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};
use wrapt_core::principal::DataClass;
use wrapt_identity::GrantTarget;

async fn search(w: &World, who: &super::fixture::Browser, q: &str) -> Vec<String> {
    let (s, b): (u16, Value) = w
        .get(who, "/api/v1/search", &format!("/api/v1/search?q={q}"))
        .await;
    assert_eq!(s, 200, "{b}");
    b["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn crm_entities_are_searchable_and_the_email_only_for_pii_holders() {
    let w = World::new().await;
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
    w.company(json!({"name": "Kestrel Robotics", "website": "https://kestrel-robotics.example", "deal": {}}))
        .await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            Some(json!({"full_name": "Jonas Example", "emails": [{"email": "jonas@orchardmail.example"}]})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies/{key}/contacts",
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": "P-1", "title": "CTO"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    w.drain().await;
    // The company is found by name and by domain; its deal by the same name.
    let mut by_name = search(&w, &w.tom, "kestrel").await;
    by_name.sort();
    assert_eq!(by_name, ["C-1", "D-1"]);
    assert!(
        search(&w, &w.tom, "kestrel-robotics.example")
            .await
            .contains(&"C-1".to_owned())
    );
    // The person is found by name for everyone, by email only with the class.
    assert_eq!(search(&w, &w.tom, "jonas").await, ["P-1"]);
    assert!(search(&w, &w.tom, "orchardmail").await.is_empty());
    assert!(search(&w, &w.maya, "orchardmail").await == ["P-1"]);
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
    assert!(search(&w, &w.tom, "orchardmail").await == ["P-1"]);
    // Deleting the company removes its documents (and its deal's).
    let (s, b) = w
        .call(
            &w.maya,
            "DELETE",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-1",
            None,
        )
        .await;
    assert_eq!(s, 204, "{b}");
    w.drain().await;
    assert!(
        search(&w, &w.tom, "kestrel")
            .await
            .iter()
            .all(|r| r != "C-1" && r != "D-1")
    );
}
