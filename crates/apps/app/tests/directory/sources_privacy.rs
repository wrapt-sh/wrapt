//! The creation sources in the Record of Processing Activities (ADR-0126 section 9): each with
//! its purpose, its legal basis, what it collects and whether it runs now. Needs
//! `WRAPT_TEST_DATABASE_URL`. Fictional data only.

use serde_json::{Value, json};
use wrapt_plugins_api::PluginState;

use crate::support::sources::{Admin, serve};
use crate::support::{
    MAYA, app_with, body_json, http_app, load_fixture_people, mcp, send, sync_jobs,
};

async fn activities(admin: &Admin) -> Vec<Value> {
    let (status, ropa) = admin
        .call("GET", "/api/v1/admin/privacy/registry", None, None)
        .await;
    assert_eq!(status, 200, "{ropa}");
    ropa["activities"].as_array().unwrap().clone()
}

fn states(activities: &[Value]) -> Vec<(&str, &str)> {
    activities
        .iter()
        .map(|a| (a["id"].as_str().unwrap(), a["state"].as_str().unwrap()))
        .collect()
}

/// No agent, no tool and no command switches a source or adds its earlier records.
#[tokio::test]
async fn no_tool_reaches_the_creation_sources() {
    let t = app_with(Vec::new()).await;
    load_fixture_people(&t).await;
    let token = mcp::pat(&t, MAYA).await;
    let public = http_app(&t);
    let res = send(&public, mcp::list("localhost:5173", Some(&token)), None).await;
    let tools = mcp::tool_names(&body_json(res).await);
    assert!(!tools.is_empty());
    let forbidden = ["source", "backfill", "directory_switch"];
    let found: Vec<&String> = tools
        .iter()
        .filter(|name| forbidden.iter().any(|f| name.contains(f)))
        .collect();
    assert!(found.is_empty(), "{found:?}");
}

#[tokio::test]
async fn ropa_lists_sources_with_state() {
    let t = app_with(Vec::new()).await;
    sync_jobs(&t).await;
    load_fixture_people(&t).await;
    serve(&t).await;
    let admin = Admin::new(&t).await;
    let all = activities(&admin).await;
    assert_eq!(
        states(&all),
        [
            ("meetings.guests", "off"),
            ("revenue.paying_customers", "off"),
            ("web-analytics.product_signups", "off"),
            ("web-analytics.identified_visitors", "off"),
        ],
        "every source is there, whether it runs or not"
    );
    assert_eq!(
        all[0],
        json!({
            "id": "meetings.guests",
            "module": "meetings",
            "label": "Meeting guests",
            "purpose": "Keep a record of the people you meet",
            "legal_basis": "legitimate_interest",
            "data": ["Email", "Display name", "Which meeting"],
            "grant_class": "crm.pii",
            "state": "off",
            "since": null,
        })
    );
    admin.switch("meetings.guests", true).await;
    admin.switch("revenue.paying_customers", true).await;
    super::merge::force_state(&t, "revenue", PluginState::Disabled).await;
    let all = activities(&admin).await;
    assert_eq!(
        states(&all)[..3],
        [
            ("meetings.guests", "on"),
            ("revenue.paying_customers", "unavailable"),
            ("web-analytics.product_signups", "off"),
        ]
    );
    assert!(all[0]["since"].is_string(), "{}", all[0]);
    // A plugin update that changes the statement stops the source.
    sqlx::query("UPDATE directory.creation_source SET statement_version = 'earlier'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        states(&activities(&admin).await)[0],
        ("meetings.guests", "needs_confirmation")
    );
}
