//! The Campaigns read tools (plan group B): ACL, the 24,000-character cap with an opaque cursor,
//! `dc:crm.pii` and `dc:revenue` handling, redaction of self-reported answers, and the real
//! measurement service (CM3a) behind `campaigns.performance` and `campaigns.leads`.

use serde_json::{Value, json};
use wrapt_campaigns::LateCampaigns;
use wrapt_campaigns::ports::{DealFacts, RevenueState};
use wrapt_campaigns_api::Money;
use wrapt_core::Ctx;
use wrapt_core::ErrorCode;
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_mcp_api::{ToolCall, ToolError};

use crate::support::{Fx, cmd, create, member};

fn tools_with(fx: &Fx) -> Vec<wrapt_mcp_api::ToolSpec> {
    let late = LateCampaigns::new();
    late.set(fx.deps.clone());
    wrapt_campaigns::mcp_tools(late)
}

async fn call(
    tools: &[wrapt_mcp_api::ToolSpec],
    name: &str,
    cx: &Ctx,
    args: Value,
) -> Result<Value, ToolError> {
    let tool = tools.iter().find(|t| t.name == name).unwrap();
    (tool.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .map(|o| o.value)
}

fn with_classes(fx: &Fx, n: u128, classes: &[DataClass]) -> Ctx {
    let p: Principal =
        member(n).with_data_classes(DataClassSet::from_iter(classes.iter().copied()));
    fx.cx(p)
}

#[tokio::test]
async fn list_hides_a_restricted_campaign_from_a_non_member() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    fx.live(&member(1), "Open one").await;
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Secret one", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let outsider = fx.cx(member(2));
    let out = call(&tools, "campaigns.list", &outsider, json!({}))
        .await
        .unwrap();
    let names: Vec<&str> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Open one"]);
    let owner = call(&tools, "campaigns.list", &fx.cx(member(1)), json!({}))
        .await
        .unwrap();
    assert_eq!(owner["items"].as_array().unwrap().len(), 2);
    // The restricted campaign is not_found through every read tool, measurement included.
    for (name, args) in [
        ("campaigns.get", json!({"key": secret.key})),
        ("campaigns.spend", json!({"key": secret.key})),
        ("campaigns.performance", json!({"key": secret.key})),
        ("campaigns.leads", json!({"key": secret.key})),
    ] {
        let e = call(&tools, name, &outsider, args).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound, "{name}");
    }
}

#[tokio::test]
async fn list_filters_by_status_and_text_and_rejects_a_bad_limit() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    fx.live(&member(1), "Launch week").await;
    fx.draft(&member(1), "Quiet draft").await;
    let cx = fx.cx(member(1));
    let live = call(&tools, "campaigns.list", &cx, json!({"status": ["live"]}))
        .await
        .unwrap();
    assert_eq!(live["items"].as_array().unwrap().len(), 1);
    let q = call(&tools, "campaigns.list", &cx, json!({"q": "Quiet"}))
        .await
        .unwrap();
    assert_eq!(q["items"][0]["name"], "Quiet draft");
    for bad in [0, 101] {
        let e = call(&tools, "campaigns.list", &cx, json!({"limit": bad}))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ValidationFailed);
    }
    let e = call(&tools, "campaigns.list", &cx, json!({"cursor": "garbage"}))
        .await
        .unwrap_err();
    assert!(matches!(
        e.code,
        ErrorCode::ValidationFailed | ErrorCode::InvalidQuery
    ));
}

#[tokio::test]
async fn list_pages_with_an_opaque_cursor_and_stays_under_the_cap() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let big = "x".repeat(190);
    for i in 0..60 {
        let c = fx
            .service
            .create(
                &fx.cx(member(1)),
                create(json!({"name": format!("{big} {i}"), "channels": ["email","social","paid","events","webinar"]})),
            )
            .await
            .unwrap();
        drop(c);
    }
    let cx = fx.cx(member(1));
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let args = match &cursor {
            Some(c) => json!({"limit": 100, "cursor": c}),
            None => json!({"limit": 100}),
        };
        let out = call(&tools, "campaigns.list", &cx, args).await.unwrap();
        assert!(serde_json::to_string(&out).unwrap().chars().count() <= 24_000);
        for i in out["items"].as_array().unwrap() {
            seen.push(i["key"].as_str().unwrap().to_owned());
        }
        pages += 1;
        match out["next_cursor"].as_str() {
            Some(c) => {
                assert_eq!(out["truncated"], true);
                cursor = Some(c.to_owned());
            }
            None => break,
        }
        assert!(pages < 20);
    }
    assert!(pages >= 2, "the cap must split 60 large rows");
    let mut unique = seen.clone();
    unique.sort();
    unique.dedup();
    assert_eq!((seen.len(), unique.len()), (60, 60), "no gaps, no repeats");
}

#[tokio::test]
async fn get_returns_the_campaign_windows_goal_and_headline() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let c = fx.live(&member(1), "Detailed").await;
    let out = call(
        &tools,
        "campaigns.get",
        &fx.cx(member(1)),
        json!({"key": c.key}),
    )
    .await
    .unwrap();
    assert_eq!(out["campaign"]["key"], c.key.as_str());
    assert!(out["campaign"]["goal"]["metric_key"].is_string());
    assert!(!out["readout_windows"].as_array().unwrap().is_empty());
    assert_eq!(out["headline"]["key"], c.key.as_str());
    let e = call(
        &tools,
        "campaigns.get",
        &fx.cx(member(1)),
        json!({"key": "MC-999"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let e = call(
        &tools,
        "campaigns.get",
        &fx.cx(member(1)),
        json!({"key": c.key, "x": 1}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn get_leaves_out_a_description_that_breaks_the_cap() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let owner = fx.cx(member(1));
    let c = fx
        .service
        .create(
            &owner,
            create(json!({"name": "Long text", "description": {"type":"doc","content":[{"type":"text","text":"y".repeat(30_000)}]}})),
        )
        .await
        .unwrap();
    let out = call(&tools, "campaigns.get", &owner, json!({"key": c.key}))
        .await
        .unwrap();
    assert!(serde_json::to_string(&out).unwrap().chars().count() <= 24_000);
    assert_eq!(out["campaign"]["description_omitted"], true);
}

fn usd(n: i64) -> Money {
    Money {
        amount_minor: n,
        currency: "USD".into(),
    }
}

#[tokio::test]
async fn performance_returns_measurement_and_funnel_and_hides_revenue_without_the_class() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let owner = member(1);
    let c = fx.live(&owner, "Measured").await;
    fx.evaluator.set(Some(40.0));
    fx.service
        .add_spend(
            &fx.cx(owner.clone()),
            &c.key,
            cmd(json!({"date": "2026-10-20", "amount": {"amount_minor": 20_000, "currency": "USD"}})),
        )
        .await
        .unwrap();
    *fx.funnel.deals.lock().unwrap() = DealFacts {
        qualified: 2,
        pipeline: vec![usd(480_000)],
        won: 1,
        revenue: RevenueState::Known {
            won_value: vec![usd(900_000)],
            mrr: vec![],
        },
    };
    let plain = call(
        &tools,
        "campaigns.performance",
        &fx.cx(member(1)),
        json!({"key": c.key}),
    )
    .await
    .unwrap();
    assert_eq!(plain["measurement"]["goal"]["current"], 40.0);
    assert_eq!(plain["revenue_hidden"], true);
    let stages = plain["funnel"]["stages"].as_array().unwrap();
    for s in stages {
        let key = s["key"].as_str().unwrap();
        if key == "pipeline" || key == "won" {
            assert!(s["amount"].is_null(), "{key}");
            assert_eq!(s["available"], false);
        }
        if key == "spend" {
            assert_eq!(s["amount"][0]["amount_minor"], 20_000);
        }
    }
    assert!(plain["funnel"]["pipeline_per_spend"]["ratio"].is_null());
    let rich = call(
        &tools,
        "campaigns.performance",
        &with_classes(&fx, 1, &[DataClass::Revenue]),
        json!({"key": c.key}),
    )
    .await
    .unwrap();
    assert_eq!(rich["revenue_hidden"], false);
    assert_eq!(rich["funnel"]["pipeline_per_spend"]["ratio"], 24.0);
    let won = rich["funnel"]["stages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == "won")
        .unwrap();
    assert_eq!(won["amount"][0]["amount_minor"], 900_000);
}

async fn link_people(fx: &Fx, c: &str, n: usize, text: &str) {
    let cx = fx.cx(member(1));
    for i in 1..=n {
        let key = format!("P-{i}");
        fx.keys.person(&key);
        fx.keys.brief(
            &key,
            &format!("Fictional Person {i}"),
            Some((&format!("C-{i}"), &format!("Example Co {i}"))),
        );
        fx.service
            .add_lead(
                &cx,
                c,
                cmd(json!({"person_key": key, "evidence": {"text": text}})),
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn leads_name_people_only_with_crm_pii_and_redact_self_reported_answers() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let c = fx.live(&member(1), "Leads").await;
    link_people(&fx, &c.key, 3, "met at the booth").await;
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, models, evidence, created_at) \
         VALUES ($1, $2, 'P-1', 'self_reported', '{}', '{\"text\": \"podcast with jane\"}'::jsonb, now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(c.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let plain = call(
        &tools,
        "campaigns.leads",
        &fx.cx(member(1)),
        json!({"key": c.key}),
    )
    .await
    .unwrap();
    assert_eq!(plain["items"].as_array().unwrap().len(), 3);
    assert_eq!(plain["identities_hidden"], 3);
    let text = serde_json::to_string(&plain).unwrap();
    assert!(!text.contains("Fictional Person") && !text.contains("P-1\""));
    assert!(
        !text.contains("podcast"),
        "self-reported answers are redacted"
    );
    assert!(
        !text.contains("met at the booth"),
        "evidence names people: dc:crm.pii only"
    );
    assert!(text.contains("Example Co 1"));
    for item in plain["items"].as_array().unwrap() {
        assert!(item["person"].is_null() && item["person_key"].is_null());
    }
    let seen = call(
        &tools,
        "campaigns.leads",
        &with_classes(&fx, 1, &[DataClass::CrmPii]),
        json!({"key": c.key}),
    )
    .await
    .unwrap();
    assert_eq!(seen["identities_hidden"], 0);
    let first = seen["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["person_key"] == "P-1")
        .unwrap();
    assert_eq!(first["person"]["name"], "Fictional Person 1");
    let text = serde_json::to_string(&seen).unwrap();
    assert!(text.contains("met at the booth"));
    assert!(!text.contains("podcast"));
}

#[tokio::test]
async fn leads_page_under_the_cap_with_the_services_cursor() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let c = fx.live(&member(1), "Many leads").await;
    link_people(&fx, &c.key, 100, &"z".repeat(400)).await;
    let cx = with_classes(&fx, 1, &[DataClass::CrmPii]);
    let mut total = 0;
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let args = match &cursor {
            Some(n) => json!({"key": c.key, "limit": 100, "cursor": n}),
            None => json!({"key": c.key, "limit": 100}),
        };
        let out = call(&tools, "campaigns.leads", &cx, args).await.unwrap();
        assert!(serde_json::to_string(&out).unwrap().chars().count() <= 24_000);
        total += out["items"].as_array().unwrap().len();
        pages += 1;
        match out["next_cursor"].as_str() {
            Some(n) => cursor = Some(n.to_owned()),
            None => break,
        }
        assert!(pages < 100);
    }
    assert_eq!(total, 100);
    assert!(pages > 1);
    let e = call(
        &tools,
        "campaigns.leads",
        &cx,
        json!({"key": c.key, "limit": 101}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn spend_lists_entries_with_totals_burn_and_an_opaque_cursor() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let c = fx.live(&member(1), "Spending").await;
    let owner = fx.cx(member(1));
    for day in 1..=5 {
        fx.service
            .add_spend(
                &owner,
                &c.key,
                crate::support::cmd(json!({
                    "date": format!("2026-10-0{day}"),
                    "amount": {"amount_minor": 1000 * day, "currency": "USD"},
                    "channel": "paid", "note": format!("entry {day}")
                })),
            )
            .await
            .unwrap();
    }
    let first = call(
        &tools,
        "campaigns.spend",
        &owner,
        json!({"key": c.key, "limit": 2}),
    )
    .await
    .unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["total"]["amount_minor"], 15_000);
    let next = first["next_cursor"].as_str().unwrap().to_owned();
    let second = call(
        &tools,
        "campaigns.spend",
        &owner,
        json!({"key": c.key, "limit": 10, "cursor": next}),
    )
    .await
    .unwrap();
    assert_eq!(second["items"].as_array().unwrap().len(), 3);
    assert!(second["next_cursor"].is_null());
    let e = call(
        &tools,
        "campaigns.spend",
        &owner,
        json!({"key": c.key, "cursor": "nope"}),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn an_agent_reads_with_its_owners_visibility() {
    let fx = Fx::new().await;
    let tools = tools_with(&fx);
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Hidden", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    // A thread agent acting for user 2 cannot read it; one acting for the owner can.
    let (a2, p2) = crate::support::agent(2, wrapt_core::actor::AgentKind::Thread, false);
    let cx2 = Ctx::builder(a2, p2, fx.clock.clone()).build().unwrap();
    let e = call(&tools, "campaigns.get", &cx2, json!({"key": secret.key}))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    let (a1, p1) = crate::support::agent(1, wrapt_core::actor::AgentKind::Thread, false);
    let cx1 = Ctx::builder(a1, p1, fx.clock.clone()).build().unwrap();
    call(&tools, "campaigns.get", &cx1, json!({"key": secret.key}))
        .await
        .unwrap();
}
