//! CRM refs through the composed app (CC4 D13): `C-n`, `P-n` and `D-n` resolve to their canonical
//! routes with the graph title and chip, links are readable, and live boards are registered.
use super::fixture::World;
use serde_json::json;

#[tokio::test]
async fn crm_refs_resolve_to_their_canonical_routes_with_titles_and_chips() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, p) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            Some(json!({"full_name": "Jonas Example"})),
        )
        .await;
    assert_eq!(s, 201, "{p}");
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies/{key}/contacts",
            "/api/v1/companies/C-1/contacts",
            Some(json!({"person": "P-1"})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    for (key, url, title, chip) in [
        ("C-1", "/crm/companies/C-1", "Kestrel Robotics", "active"),
        ("P-1", "/crm/people/P-1", "Jonas Example", "active"),
        ("D-1", "/crm/deals/D-1", "Kestrel Robotics", "inbound"),
    ] {
        let (s, b) = w
            .get(&w.tom, "/api/v1/refs/{ref}", &format!("/api/v1/refs/{key}"))
            .await;
        assert_eq!(s, 200, "{key}: {b}");
        assert_eq!(b["url"], url, "{b}");
        assert_eq!(b["title"], title, "{b}");
        assert_eq!(b["chip_state"], chip, "{b}");
        // The Directory owns the person and company prefixes since release R2 (DR5b).
        let owner = if key.starts_with('D') {
            "crm"
        } else {
            "directory"
        };
        assert_eq!(b["module"], owner, "{b}");
    }
    // The company shows its deal and its employee through the links page.
    let (s, b) = w
        .get(&w.tom, "/api/v1/refs/{ref}/links", "/api/v1/refs/C-1/links")
        .await;
    assert_eq!(s, 200, "{b}");
    let text = b.to_string();
    assert!(
        text.contains("deal_of") && text.contains("works_at"),
        "{text}"
    );
    assert!(text.contains("D-1") && text.contains("P-1"), "{text}");
    // A key nobody registered is unavailable, like one the caller cannot read.
    let (s, b) = w
        .get(&w.tom, "/api/v1/refs/{ref}", "/api/v1/refs/C-99")
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["state"], "unavailable");
}

#[tokio::test]
async fn companies_people_and_deals_are_realtime_collections() {
    let w = World::new().await;
    let realtime = wrapt_app::realtime::ServerRealtime::new(&w.t.app).unwrap();
    let registry = realtime.handle().hub().registry();
    for (key, collection) in [("C-1", "companies"), ("P-1", "people"), ("D-1", "deals")] {
        let r: wrapt_core::refs::Ref = key.parse().unwrap();
        assert_eq!(
            registry.collection_of(&r).as_deref(),
            Some(collection),
            "{key}"
        );
    }
}

#[tokio::test]
async fn refs_resolve_batches_company_person_and_deal_chips_in_request_order() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, p) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/people",
            "/api/v1/people",
            Some(json!({"full_name": "Jonas Example"})),
        )
        .await;
    assert_eq!(s, 201, "{p}");
    let (s, b) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs:resolve",
            "/api/v1/refs:resolve?refs=D-1,P-1,C-1",
            None,
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let items = b["items"].as_array().unwrap();
    let got: Vec<_> = items
        .iter()
        .map(|i| {
            (
                i["ref"].as_str().unwrap(),
                i["entity_type"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [("D-1", "deal"), ("P-1", "person"), ("C-1", "company")],
        "{b}"
    );
    assert!(
        items.iter().all(|i| i["module"]
            == if i["entity_type"] == "deal" {
                "crm"
            } else {
                "directory"
            }),
        "{b}"
    );
    assert_eq!(items[2]["title"], "Kestrel Robotics", "{b}");
}
