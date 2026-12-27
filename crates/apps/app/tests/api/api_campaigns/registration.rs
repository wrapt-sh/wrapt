//! What the adapter registers: every operation of plan section 4 in the server's document, no
//! `PUT`, and the module in the settings and graph.

use crate::api_campaigns::client::Api;

#[tokio::test]
async fn the_adapter_mounts_every_operation_in_the_servers_document() {
    let api = Api::new().await;
    let doc = api.spec.document();
    let c = "/api/v1/campaigns";
    for (path, method, id) in [
        ("", "get", "campaigns_list"),
        ("", "post", "campaigns_create"),
        (":query", "post", "campaigns_query"),
        (":utm", "post", "campaigns_utm"),
        ("/templates", "get", "campaigns_templates"),
        ("/templates", "post", "campaigns_template_create"),
        ("/templates/{id}", "patch", "campaigns_template_update"),
        ("/templates/{id}", "delete", "campaigns_template_delete"),
        ("/calendar", "get", "campaigns_calendar_get"),
        ("/portfolio", "get", "campaigns_portfolio_get"),
        ("/currency", "get", "campaigns_currency_get"),
        ("/currency:change", "post", "campaigns_currency_change"),
        ("/{key}", "get", "campaigns_get"),
        ("/{key}", "patch", "campaigns_update"),
        ("/{key}", "delete", "campaigns_delete"),
        ("/{key}:plan", "post", "campaigns_plan"),
        ("/{key}:launch", "post", "campaigns_launch"),
        ("/{key}:pause", "post", "campaigns_pause"),
        ("/{key}:resume", "post", "campaigns_resume"),
        ("/{key}:stop", "post", "campaigns_stop"),
        ("/{key}:complete", "post", "campaigns_complete"),
        ("/{key}:measure", "post", "campaigns_measure"),
        ("/{key}:close", "post", "campaigns_close"),
        ("/{key}:reopen", "post", "campaigns_reopen"),
        ("/{key}:correctVerdict", "post", "campaigns_correct_verdict"),
        ("/{key}:headline", "get", "campaigns_headline"),
        (
            "/{key}/attendees:import",
            "post",
            "campaigns_attendees_import",
        ),
        ("/{key}/experiment", "get", "campaigns_experiment_get"),
        ("/{key}:setExperiment", "post", "campaigns_experiment_set"),
        ("/{key}/goals", "get", "campaigns_goals_list"),
        ("/{key}/goals", "post", "campaigns_goals_set"),
        ("/{key}/links", "get", "campaigns_links_list"),
        ("/{key}/links", "post", "campaigns_links_create"),
        (
            "/{key}/links/{code}:archive",
            "post",
            "campaigns_links_archive",
        ),
        ("/{key}/spend", "get", "campaigns_spend_list"),
        ("/{key}/spend", "post", "campaigns_spend_create"),
        ("/{key}/spend/{id}", "patch", "campaigns_spend_update"),
        ("/{key}/spend/{id}", "delete", "campaigns_spend_delete"),
        ("/{key}/tasks", "get", "campaigns_tasks_list"),
        ("/{key}/tasks", "post", "campaigns_tasks_create"),
        ("/{key}/readouts", "get", "campaigns_readouts_list"),
        (
            "/{key}/readouts/{window}:take",
            "post",
            "campaigns_readouts_take",
        ),
        (
            "/{key}/readouts/{window}:waive",
            "post",
            "campaigns_readouts_waive",
        ),
    ] {
        let full = format!("{c}{path}");
        assert_eq!(
            doc["paths"][&full][method]["operationId"], id,
            "{method} {full}"
        );
    }
    // No PUT anywhere in the module.
    for (path, item) in doc["paths"].as_object().unwrap() {
        if path.starts_with(c) {
            assert!(item.get("put").is_none(), "PUT {path}");
        }
    }
}

#[tokio::test]
async fn collection_level_methods_route_beside_the_item_path() {
    let api = Api::new().await;
    let maya = &api.maya;
    // `templates` and `:utm` are not read as a campaign key.
    let r = api
        .call(
            maya,
            "GET",
            "/api/v1/campaigns/templates",
            "/api/v1/campaigns/templates",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body.as_array().unwrap().len(), 11);
    let r = api
        .call(
            maya,
            "POST",
            "/api/v1/campaigns:utm",
            "/api/v1/campaigns:utm",
            &[],
            Some(serde_json::json!({
                "destination_url": "https://www.example.com/webinar?ref=x",
                "slug": "spring-launch", "source": "LinkedIn", "medium": "Social"
            })),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let url = r.body["url"].as_str().unwrap();
    assert!(
        url.contains("utm_source=linkedin") && url.contains("utm_campaign=spring-launch"),
        "{url}"
    );
    assert!(url.contains("ref=x"), "{url}");
    // A key that does not exist is still a campaign key.
    let r = api.get(maya, "MC-999", "").await;
    assert_eq!((r.status, r.code()), (404, "not_found"), "{}", r.show());
}
