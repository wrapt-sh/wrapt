//! Meetings and the real CRM through the composed app (CC3 G3): matching, the category, the CRM
//! timeline feed, a private meeting, the CRM suggestion and "Add to CRM". The CRM is on by
//! default (`crm.enabled`); the Granola fake supplies the external meetings ("Northwind kickoff"
//! and "Contoso discovery call"). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::meetings_world;
use crate::support;

use meetings_world::{World, settle, world};
use serde_json::{Value, json};

async fn meeting_of(w: &World, event: &str) -> String {
    sqlx::query_scalar::<_, String>(
        "SELECT 'M-' || number FROM meetings.meeting WHERE source_event_id = $1",
    )
    .bind(event)
    .fetch_one(w.api.t.test.admin())
    .await
    .unwrap_or_else(|_| panic!("no meeting for {event}"))
}

async fn detail(w: &World, who: &support::integrations::Session, key: &str) -> Value {
    let uri = format!("/api/v1/meetings/{key}");
    let (status, body, _) = w.api.call_with(Some(who), "GET", &uri, None, &[]).await;
    assert_eq!(status, 200, "{body}");
    body
}

/// The CRM's suggestion for `domain`: its state and whether `user` is among its recipients (the
/// owners the CRM asked; it raises one Inbox item for each, unless the Inbox folds it into a
/// group, which depends on how many items the person already has).
async fn suggestion(w: &World, domain: &str, user: &str) -> Option<(String, bool)> {
    sqlx::query_as(
        "SELECT state, $2::uuid = ANY(recipients) FROM crm.company_suggestion WHERE domain = $1",
    )
    .bind(domain)
    .bind(user)
    .fetch_optional(w.api.t.test.admin())
    .await
    .unwrap()
}

async fn timeline(w: &World, who: &support::integrations::Session) -> Value {
    let (status, body, _) = w
        .api
        .call_with(
            Some(who),
            "GET",
            "/api/v1/companies/C-1/timeline",
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    body
}

fn meeting_items(page: &Value) -> Vec<&Value> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| {
            i["kind"]
                .as_str()
                .is_some_and(|k| k.starts_with("meeting."))
        })
        .collect()
}

#[tokio::test]
async fn a_known_company_domain_gives_the_company_the_category_and_a_timeline_item() {
    let w = world().await;
    let key = meeting_of(&w, "evt_northwind_kickoff").await;

    // The CRM does not know northwind.example yet: a suggestion, no company, no category.
    let before = detail(&w, &w.ada, &key).await;
    assert_eq!(before["kind"], "external");
    assert_eq!(before["category"], "unknown");
    assert_eq!(before["companies"].as_array().unwrap().len(), 0);
    assert_eq!(before["crm_suggestions"][0]["domain"], "northwind.example");

    // Someone adds the company with the domain: the CRM announces it and Meetings matches again.
    let (status, company, _) = w
        .api
        .call_with(
            Some(&w.maya),
            "POST",
            "/api/v1/companies",
            Some(&json!({
                "name": "Northwind Traders",
                "website": "northwind.example",
                "relationship": "customer"
            })),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{company}");
    assert_eq!(company["key"], "C-1");
    settle(&w.api).await;

    let after = detail(&w, &w.ada, &key).await;
    assert_eq!(after["category"], "customer", "{after}");
    assert_eq!(after["companies"][0]["ref"], "C-1");
    assert_eq!(after["companies"][0]["name"], "Northwind Traders");
    assert_eq!(after["companies"][0]["relationship"], "customer");
    assert_eq!(after["companies"][0]["primary"], true);
    assert!(after["crm_suggestions"].as_array().unwrap().is_empty());
    let nora = after["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == "nora@northwind.example")
        .unwrap();
    assert!(
        nora["person"]["ref"]
            .as_str()
            .is_some_and(|r| r.starts_with("P-")),
        "the CRM person is shown by key: {nora}"
    );
    assert!(nora["person"]["name"].as_str().is_some());

    // The CRM timeline has the meeting.
    let page = timeline(&w, &w.maya).await;
    // Both Northwind meetings of the fixture (the kickoff and the review) are on the company.
    let items = meeting_items(&page);
    assert_eq!(items.len(), 2, "{page}");
    assert!(items.iter().any(|i| i["subject_ref"] == key), "{page}");

    // The owner makes it private: a non-participant sees nothing of it, and the title is gone
    // from the CRM's own copy.
    let uri = format!("/api/v1/meetings/{key}");
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.ada),
            "PATCH",
            &uri,
            Some(&json!({"visibility": "private"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    settle(&w.api).await;
    let tom = timeline(&w, &w.ben).await;
    assert!(
        meeting_items(&tom).iter().all(|i| i["subject_ref"] != key),
        "{tom}"
    );
    assert!(
        tom["hidden_count"].as_i64().unwrap() >= 1,
        "the private meeting is counted as hidden: {tom}"
    );
    assert!(!tom.to_string().contains("Northwind kickoff"), "{tom}");
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM crm.timeline_item WHERE source_module = 'meetings'",
    )
    .fetch_all(w.api.t.test.admin())
    .await
    .unwrap();
    assert!(!stored.is_empty());
    assert!(
        stored.iter().all(|p| !p.contains("Northwind kickoff")),
        "the CRM stores no title of a private meeting: {stored:?}"
    );
}

#[tokio::test]
async fn an_unknown_domain_gives_a_suggestion_and_add_to_crm_matches_again() {
    let w = world().await;
    let key = meeting_of(&w, "evt_contoso_discovery").await;
    let before = detail(&w, &w.ada, &key).await;
    assert_eq!(before["crm_suggestions"][0]["domain"], "contoso.example");
    assert_eq!(before["crm_suggestions"][0]["derived_name"], "Contoso");
    assert_eq!(
        before["capabilities"]["can_decide_crm"], true,
        "Ada owns the meeting"
    );
    assert_eq!(before["companies"].as_array().unwrap().len(), 0);

    // The CRM keeps the suggestion for the meeting owner (and raises its Inbox item).
    let ada = "0192bbbb-0000-7000-8000-000000000001";
    assert_eq!(
        suggestion(&w, "contoso.example", ada).await,
        Some(("open".to_owned(), true)),
        "the CRM asked the owner"
    );

    // Ben sees the suggestion but is not offered the decision: he does not own the meeting.
    let ben = detail(&w, &w.ben, &key).await;
    assert_eq!(ben["capabilities"]["can_decide_crm"], false);
    let uri = format!("/api/v1/meetings/{key}:addToCrm");

    // The owner adds the company; the meeting is matched again and the CRM closes its suggestion.
    let (status, body, _) = w
        .api
        .call_with(
            Some(&w.ada),
            "POST",
            &uri,
            Some(&json!({"domain": "contoso.example", "name": "Contoso Ltd"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    settle(&w.api).await;
    let after = detail(&w, &w.ada, &key).await;
    assert_eq!(after["companies"][0]["name"], "Contoso Ltd", "{after}");
    assert!(after["crm_suggestions"].as_array().unwrap().is_empty());
    assert_eq!(
        suggestion(&w, "contoso.example", ada).await.map(|s| s.0),
        Some("added".to_owned()),
        "the CRM closed the suggestion"
    );
}
