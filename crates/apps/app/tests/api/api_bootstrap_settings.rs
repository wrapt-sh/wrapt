//! KR11 A4: bootstrap exposes effective public values and gates for the requesting user.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::TOM;
use support::build::{members_of_this_build, of_this_build};
use support::settings::{BOOTSTRAP, GATE, RELEASE, SettingsApi};

#[tokio::test]
async fn default_bootstrap_has_maintenance_and_the_module_gates_but_never_the_admin_release_key() {
    let api = SettingsApi::new().await;
    let (body, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(
        body["settings"],
        members_of_this_build(
            json!({"ab.show_chance_to_beat": false, "product.default_dashboard": "product-health", "system.instance_name": {"name": "Wrapt"}, "system.maintenance": {"read_only": false}})
        )
    );
    assert_eq!(
        body["features"],
        json!(of_this_build(&[
            "ab.enabled",
            "analytics.attribution_readouts",
            "analytics.enabled",
            "boards.enabled",
            "campaigns.enabled",
            "crm.enabled",
            "loops.enabled",
            "meetings.enabled",
            "notes.enabled",
            "outreach.enabled",
            "product.enabled",
            "revenue.enabled",
            "tasks.enabled",
            "threads.enabled",
            "web.enabled"
        ]))
    );
    assert!(!body.to_string().contains("system.release"));
    // Projects (ADR-0112): isolation is off and the one "Default" project is there for everyone.
    assert_eq!(body["isolation"], false);
    assert_eq!(body["projects"].as_array().unwrap().len(), 1);
    assert_eq!(body["projects"][0]["slug"], "default");
    api.check(
        api.maya.request(
            "PATCH",
            RELEASE,
            Some(json!({"value": {
                "server_version": "2026.10.24+announcement", "min_client_version": "2"
            }})),
        ),
        200,
    )
    .await;
    for browser in [&api.maya, &api.tom] {
        let (body, _) = api
            .check(browser.request("GET", BOOTSTRAP, None), 200)
            .await;
        assert_eq!(
            body["settings"],
            members_of_this_build(
                json!({"ab.show_chance_to_beat": false, "product.default_dashboard": "product-health", "system.instance_name": {"name": "Wrapt"}, "system.maintenance": {"read_only": false}})
            )
        );
        assert_eq!(
            body["features"],
            json!(of_this_build(&[
                "ab.enabled",
                "analytics.attribution_readouts",
                "analytics.enabled",
                "boards.enabled",
                "campaigns.enabled",
                "crm.enabled",
                "loops.enabled",
                "meetings.enabled",
                "notes.enabled",
                "outreach.enabled",
                "product.enabled",
                "revenue.enabled",
                "tasks.enabled",
                "threads.enabled",
                "web.enabled"
            ]))
        );
        assert!(!body.to_string().contains("system.release"));
        assert!(!body.to_string().contains("announcement"));
    }
}

#[tokio::test]
async fn a_targeted_gate_is_evaluated_for_the_requesting_user() {
    let api = SettingsApi::new().await;
    api.check(
        api.maya.request(
            "PATCH",
            GATE,
            Some(json!({"value": {"all": false, "users": [TOM]}})),
        ),
        200,
    )
    .await;
    let (tom, _) = api
        .check(api.tom.request("GET", BOOTSTRAP, None), 200)
        .await;
    let (maya, _) = api
        .check(api.maya.request("GET", BOOTSTRAP, None), 200)
        .await;
    assert_eq!(
        tom["features"],
        json!(of_this_build(&[
            "ab.enabled",
            "analytics.attribution_readouts",
            "analytics.enabled",
            "boards.enabled",
            "campaigns.enabled",
            "crm.enabled",
            "loops.enabled",
            "meetings.enabled",
            "notes.enabled",
            "outreach.enabled",
            "product.enabled",
            "revenue.enabled",
            "tasks.enabled",
            "threads.enabled",
            "web.enabled"
        ]))
    );
    assert_eq!(
        maya["features"],
        json!(of_this_build(&[
            "ab.enabled",
            "analytics.attribution_readouts",
            "analytics.enabled",
            "boards.enabled",
            "campaigns.enabled",
            "crm.enabled",
            "meetings.enabled",
            "notes.enabled",
            "outreach.enabled",
            "product.enabled",
            "revenue.enabled",
            "tasks.enabled",
            "threads.enabled",
            "web.enabled"
        ]))
    );
    assert!(tom["settings"].get("loops.enabled").is_none());
    assert!(maya["settings"].get("loops.enabled").is_none());
}

#[tokio::test]
async fn a_percentage_gate_is_stable_across_repeated_bootstraps() {
    let api = SettingsApi::new().await;
    api.check(
        api.maya.request(
            "PATCH",
            GATE,
            Some(json!({"value": {"all": false, "percentage": 50}})),
        ),
        200,
    )
    .await;
    for browser in [&api.maya, &api.tom] {
        let (first, _) = api
            .check(browser.request("GET", BOOTSTRAP, None), 200)
            .await;
        for _ in 0..5 {
            let (again, _) = api
                .check(browser.request("GET", BOOTSTRAP, None), 200)
                .await;
            assert_eq!(again["features"], first["features"]);
        }
    }
}

#[tokio::test]
async fn bootstrap_settings_schema_is_an_object_with_arbitrary_member_values() {
    let doc: Value =
        serde_json::to_value(wrapt_app::http::static_document().await.unwrap()).unwrap();
    let settings = &doc["components"]["schemas"]["Bootstrap"]["properties"]["settings"];
    assert_eq!(settings["type"], "object");
    assert_eq!(settings["additionalProperties"], true);
}
