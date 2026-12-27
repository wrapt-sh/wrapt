//! The history hint of each open stage (ADR-0111 amendment 2026-11-12, CP1 T8): the sample
//! threshold, the 12-month window, what counts once, what is ignored, and what the caller may
//! read before anything is counted.

use serde_json::{Value, json};
use wrapt_core::actor::AgentKind;
use wrapt_crm::LateCrm;
use wrapt_crm_api::{CrmError, StageHint, StageHints};
use wrapt_mcp_api::ToolCall;

use crate::pricing_deals::{rule, team_offer};
use crate::support::{Fx, admin, agent, cmd, member, per_unit_price};

async fn hints(fx: &Fx) -> StageHints {
    fx.service
        .stage_hints(&fx.cx(member(1)), "sales")
        .await
        .unwrap()
}

fn of<'a>(h: &'a StageHints, stage: &str) -> &'a StageHint {
    h.items.iter().find(|i| i.stage == stage).unwrap()
}

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

/// One company with a deal that passes through `path` (open stages), then closes `won` or lost.
async fn closed(fx: &Fx, name: &str, path: &[&str], won: bool) {
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
        .await
        .unwrap();
    let key: String = sqlx::query_scalar(
        "SELECT 'D-' || d.number FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
         WHERE c.name = $1",
    )
    .bind(name)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    for stage in path {
        fx.service
            .move_deal(&cx, &key, cmd(json!({"stage": stage})), None)
            .await
            .unwrap();
    }
    let outcome = if won { "won" } else { "lost" };
    fx.service
        .close_deal(&cx, &key, cmd(json!({"outcome": outcome})), None)
        .await
        .unwrap();
}

/// `n` closed deals that entered demo, `won` of them won.
async fn through_demo(fx: &Fx, tag: &str, n: usize, won: usize) {
    for i in 0..n {
        closed(fx, &format!("{tag} {i}"), &["demo"], i < won).await;
    }
}

#[tokio::test]
async fn below_twenty_closed_deals_there_is_no_percent_but_the_counts() {
    let fx = Fx::new().await;
    through_demo(&fx, "Co", 19, 10).await;
    let h = hints(&fx).await;
    let demo = of(&h, "demo");
    assert_eq!(demo.suggested_pct, None);
    assert_eq!((demo.closed, demo.won), (19, 10));
    assert_eq!((demo.min_closed, demo.window_months), (20, 12));
}

#[tokio::test]
async fn exactly_twenty_closed_deals_give_a_whole_percent_rounded_half_up() {
    let fx = Fx::new().await;
    through_demo(&fx, "Co", 20, 7).await;
    assert_eq!(of(&hints(&fx).await, "demo").suggested_pct, Some(35));
    // 21 closed, 8 won: 38.095 rounds to 38; 22 closed with 11 won would be 50.
    through_demo(&fx, "Extra", 1, 1).await;
    assert_eq!(of(&hints(&fx).await, "demo").suggested_pct, Some(38));
}

#[tokio::test]
async fn only_open_stages_have_hints_and_the_first_stage_counts_every_deal() {
    let fx = Fx::new().await;
    through_demo(&fx, "Co", 20, 5).await;
    let h = hints(&fx).await;
    let stages: Vec<&str> = h.items.iter().map(|i| i.stage.as_str()).collect();
    assert_eq!(stages, ["inbound", "contacted", "demo", "pilot"]);
    // Every deal starts in inbound; a skipped stage is not counted.
    assert_eq!(of(&h, "inbound").closed, 20);
    assert_eq!(of(&h, "contacted").closed, 0);
    assert_eq!(of(&h, "pilot").closed, 0);
    assert_eq!(of(&h, "pilot").suggested_pct, None);
}

#[tokio::test]
async fn the_window_is_twelve_months() {
    let fx = Fx::new().await;
    // 13 months ago and 11 months ago, relative to the day the hint is read.
    at(&fx, "2025-10-01T09:00:00Z");
    for i in 0..3 {
        closed(&fx, &format!("Old {i}"), &["demo"], true).await;
    }
    at(&fx, "2025-12-01T09:00:00Z");
    for i in 0..2 {
        closed(&fx, &format!("Recent {i}"), &["demo"], false).await;
    }
    at(&fx, "2026-11-01T09:00:00Z");
    let h = hints(&fx).await;
    let demo = of(&h, "demo");
    // Only the two that entered demo 11 months ago count (and none won).
    assert_eq!((demo.closed, demo.won), (2, 0));
}

#[tokio::test]
async fn open_and_merged_deals_are_ignored_and_a_re_entry_counts_once() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    // An open deal in demo.
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Still Open", "deal": {"stage": "demo"}})),
        )
        .await
        .unwrap();
    // A deal that entered demo twice and then won.
    closed(&fx, "Twice", &["demo", "inbound", "demo"], true).await;
    // A closed deal that was merged away.
    closed(&fx, "Gone", &["demo"], true).await;
    sqlx::query(
        "UPDATE crm.deal d SET status = 'merged', closed_at = NULL, merged_into_id = (SELECT id FROM crm.deal \
         WHERE number = 1) FROM crm.company c WHERE c.id = d.company_id AND c.name = 'Gone'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let demo = of(&hints(&fx).await, "demo").clone();
    assert_eq!((demo.closed, demo.won), (1, 1));
}

#[tokio::test]
async fn a_restricted_deal_changes_neither_the_counts_nor_the_threshold() {
    let fx = Fx::new().await;
    through_demo(&fx, "Co", 20, 10).await;
    assert_eq!(of(&hints(&fx).await, "demo").suggested_pct, Some(50));
    // One deal becomes restricted: the other 19 are below the threshold for this caller.
    sqlx::query(
        "UPDATE crm.deal SET visibility = 'restricted', acl_principals = '{}' WHERE number = 1",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let demo = of(&hints(&fx).await, "demo").clone();
    assert_eq!(demo.suggested_pct, None);
    assert_eq!(demo.closed, 19);
    // A deal whose company is restricted drops out the same way.
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = '{}' \
         WHERE id = (SELECT company_id FROM crm.deal WHERE number = 2)",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(of(&hints(&fx).await, "demo").closed, 18);
}

#[tokio::test]
async fn a_resource_limited_agent_counts_only_what_its_grant_names() {
    use wrapt_core::agent::{LimitedEntity, ResourceLimit};
    let fx = Fx::new().await;
    through_demo(&fx, "Co", 20, 10).await;
    // The grant names five companies and their five deals (a deal is its own entity).
    let rows: Vec<(uuid::Uuid, String)> = sqlx::query_as(
        "(SELECT id, 'C-' || number FROM crm.company ORDER BY number LIMIT 5) \
         UNION ALL (SELECT id, 'D-' || number FROM crm.deal ORDER BY number LIMIT 5)",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let (actor, mut principal) = agent(1, AgentKind::Thread, false);
    let limit = ResourceLimit::new(rows.iter().map(|(id, n)| LimitedEntity {
        module: "crm".to_owned(),
        id: *id,
        reference: n.parse().unwrap(),
    }));
    let scope = principal.agent.take().unwrap().with_resource_limit(limit);
    principal.agent = Some(scope);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let h = fx.service.stage_hints(&cx, "sales").await.unwrap();
    let demo = of(&h, "demo");
    // Five deals are named: below the sample, so no percent and only their five.
    assert_eq!(demo.closed, 5);
    assert_eq!(demo.suggested_pct, None);
    // The same agent reads the hints through the real MCP handler (it names no pipeline).
    let spec = wrapt_crm::mcp_tools(LateCrm::clone(&fx.late))
        .into_iter()
        .find(|t| t.name == "crm.search")
        .unwrap();
    let v: Value = (spec.handler)(ToolCall {
        cx: cx.clone(),
        args: json!({"view": "stage_hints"}),
    })
    .await
    .unwrap()
    .value;
    let items = v["stage_hints"]["items"].as_array().unwrap();
    let demo = items.iter().find(|i| i["stage"] == "demo").unwrap();
    assert_eq!(demo["closed"], 5);
    assert_eq!(demo["suggested_pct"], Value::Null);
}

#[tokio::test]
async fn the_answer_names_no_deal_and_an_unknown_pipeline_is_not_found() {
    let fx = Fx::new().await;
    through_demo(&fx, "Secret Name", 3, 1).await;
    let text = serde_json::to_string(&hints(&fx).await).unwrap();
    assert!(!text.contains("Secret"), "{text}");
    assert!(!text.contains("D-"), "{text}");
    assert_eq!(
        fx.service
            .stage_hints(&fx.cx(member(1)), "no-such-pipeline")
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
}

#[tokio::test]
async fn agents_read_the_hints_through_the_tool_but_cannot_apply_them() {
    let fx = Fx::new().await;
    through_demo(&fx, "Co", 20, 7).await;
    let (actor, principal) = agent(1, AgentKind::Thread, false);
    let cx = wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let spec = wrapt_crm::mcp_tools(LateCrm::clone(&fx.late))
        .into_iter()
        .find(|t| t.name == "crm.search")
        .unwrap();
    let v: Value = (spec.handler)(ToolCall {
        cx: cx.clone(),
        args: json!({"view": "stage_hints"}),
    })
    .await
    .unwrap()
    .value;
    let items = v["stage_hints"]["items"].as_array().unwrap();
    let demo = items.iter().find(|i| i["stage"] == "demo").unwrap();
    assert_eq!(demo["suggested_pct"], 35);
    // Applying is the admin PATCH of the stage probabilities; an agent is refused.
    let e = fx
        .service
        .update_pipeline(
            &cx,
            "sales",
            cmd(json!({"pricing": {
                "mode": "stripe",
                "counted_field": {"entity": "company", "key": "seats"},
                "unit_label": "seat", "unit_label_plural": "seats",
                "include_one_time": false, "offer": [],
                "stage_probabilities": {"demo": 35},
            }})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Forbidden);
    // An admin applies it, and the stored probability follows.
    fx.catalog
        .put(per_unit_price("price_team", "prod_team", 5000, "month"));
    let mut rule = rule(team_offer());
    rule["pricing"]["stage_probabilities"] = json!({"demo": 35});
    fx.service
        .update_pipeline(&fx.cx(admin(9)), "sales", cmd(rule), None)
        .await
        .unwrap();
    let pct: i32 = fx
        .scalar("SELECT win_probability_pct FROM crm.stage WHERE key = 'demo'")
        .await;
    assert_eq!(pct, 35);
}
