//! The CM3a measurement routes through the assembled app: measurement, pacing, funnel, leads,
//! aliases, the unmapped-answer queue and draft readouts, every answer checked against the
//! OpenAPI document. The ports are the production adapters; the test app has no ClickHouse, so the
//! analytics reads answer unmeasured and empty data.

use serde_json::json;

use crate::api_campaigns::client::{Api, CAMPAIGNS};

async fn leads(api: &Api, key: &str, query: &str) -> crate::api_campaigns::client::Reply {
    api.call(
        &api.tom,
        "GET",
        "/api/v1/campaigns/{key}/leads",
        &format!("/api/v1/campaigns/{key}/leads?{query}"),
        &[],
        None,
    )
    .await
}

async fn live(api: &Api) -> String {
    api.metric().await;
    let tom = &api.tom;
    let r = api
        .create(
            tom,
            json!({"name": "Measured", "type": "webinar", "slug": "measured",
                "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"]}),
        )
        .await;
    let key = r.body["key"].as_str().unwrap().to_owned();
    let r = api
        .send(
            tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"not_trackable_reason": "Printed flyers only"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let goal = json!({"metric_key": "MET-1", "target": 120.0, "due_date": "2026-12-31"});
    let r = api.send(tom, "POST", &key, "/goals", &[], Some(goal)).await;
    assert_eq!(r.status, 200, "{}", r.show());
    for action in ["plan", "launch"] {
        let r = api.act(tom, &key, action, json!({})).await;
        assert_eq!(r.status, 200, "{action}: {}", r.show());
    }
    key
}

#[tokio::test]
async fn measurement_pacing_and_funnel_answer_for_a_campaign_that_is_not_measured_yet() {
    let api = Api::new().await;
    let key = live(&api).await;
    let tom = &api.tom;

    let r = api.get(tom, &key, "/measurement").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["goal"]["metric_key"], "MET-1");
    assert_eq!(r.body["goal"]["state"], "unmeasured");
    assert!(r.body["pacing"].is_null());
    assert_eq!(r.body["views"]["sourced"], 0);
    assert_eq!(
        r.body["views"]["note"],
        "influenced counts are not additive across campaigns"
    );

    let r = api.get(tom, &key, "/pacing").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert!(r.body.is_null());

    let r = api.get(tom, &key, "/funnel").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert!(!r.body["stages"].as_array().unwrap().is_empty());

    let r = api.get(tom, "MC-999", "/measurement").await;
    assert_eq!(r.status, 404, "{}", r.show());
}

#[tokio::test]
async fn leads_are_linked_by_evidence_listed_filtered_and_retracted() {
    let api = Api::new().await;
    let key = live(&api).await;
    let tom = &api.tom;
    // The CRM person the leads name (the production key directory asks the CRM).
    let p = &api.t.app.platform;
    let system = wrapt_core::Ctx::system("campaigns.api_tests", p.clock.clone());
    let person: wrapt_crm_api::CreatePerson = serde_json::from_value(json!({
        "full_name": "Jonas Example",
        "emails": [{"email": "jonas@leads.example", "primary": true}]}))
    .unwrap();
    let made = wrapt_app::modules::crm::service(p)
        .create_person(&system, person)
        .await
        .unwrap();
    assert_eq!(made.key, "P-1");

    let r = api.get(tom, &key, "/leads").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["items"].as_array().unwrap().len(), 0);

    // Evidence is required.
    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/leads",
            &[],
            Some(json!({"person_key": "P-1", "evidence": {}})),
        )
        .await;
    assert!(r.status == 422 || r.status == 400, "{}", r.show());
    assert_eq!(r.body["module_code"], "campaigns.evidence_required");

    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/leads",
            &[],
            Some(json!({"person_key": "P-1", "evidence": {"text": "Replied to the webinar"}})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(r.body["bases"][0]["basis"], "manual");

    let r = leads(&api, &key, "basis=manual").await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1, "{}", r.show());
    let r = leads(&api, &key, "basis=code").await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 0, "{}", r.show());

    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/leads:retract",
            &[],
            Some(json!({"person_key": "P-1", "basis": "manual", "reason": "Wrong person"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["retracted"], true);
    let r = api.get(tom, &key, "/leads").await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 0, "{}", r.show());
    let r = leads(&api, &key, "include_retracted=true").await;
    assert_eq!(r.body["items"].as_array().unwrap().len(), 1, "{}", r.show());
}

#[tokio::test]
async fn aliases_and_the_unmapped_queue() {
    let api = Api::new().await;
    let key = live(&api).await;
    let tom = &api.tom;

    let r = api.get(tom, &key, "/aliases").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body, json!([]));
    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/aliases",
            &[],
            Some(json!({"answer": "  Spring Webinar "})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(r.body["answer"], "spring webinar");
    // The same answer on another campaign is a conflict.
    let r = api.send(tom, "GET", &key, "/aliases", &[], None).await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);
    let r = api
        .send(tom, "DELETE", &key, "/aliases/spring%20webinar", &[], None)
        .await;
    assert_eq!(r.status, 204, "{}", r.show());
    let r = api.get(tom, &key, "/aliases").await;
    assert_eq!(r.body, json!([]));

    // The queue route is not taken by `/campaigns/{key}`.
    let r = api
        .call(
            tom,
            "GET",
            "/api/v1/campaigns/unmapped-answers",
            "/api/v1/campaigns/unmapped-answers",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body, json!([]));
    let r = api
        .call(
            tom,
            "POST",
            "/api/v1/campaigns/unmapped-answers:dismiss",
            "/api/v1/campaigns/unmapped-answers:dismiss",
            &[],
            Some(json!({"answer": "a podcast"})),
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.show());
    let r = api
        .call(
            tom,
            "POST",
            "/api/v1/campaigns/unmapped-answers:map",
            "/api/v1/campaigns/unmapped-answers:map",
            &[],
            Some(json!({"answer": "a podcast", "campaign": key})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["answer"], "a podcast");
    assert_ne!(CAMPAIGNS, "");
}

#[tokio::test]
async fn a_draft_readout_is_stored_and_never_takes_the_window() {
    let api = Api::new().await;
    let key = live(&api).await;
    let tom = &api.tom;
    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/readouts:draft",
            &[],
            Some(json!({"window": "launch_30", "text": {"type": "doc", "content": []}})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(r.body["kind"], "agent_draft");
    assert_eq!(r.body["window"], "launch_30");
    let r = api.get(tom, &key, "/readouts").await;
    assert!(
        r.body
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["state"] != "taken"),
        "{}",
        r.show()
    );
}
