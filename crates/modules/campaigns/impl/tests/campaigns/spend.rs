//! Manual spend: the company-currency total, history, burn against the plan, humans only.

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns_api::{CampaignsError, NewSpend, SpendPatch};

use crate::support::{Fx, agent_member, cmd, member, patch};

fn spend(v: serde_json::Value) -> NewSpend {
    cmd(v)
}

fn sp(v: serde_json::Value) -> SpendPatch {
    cmd(v)
}

fn usd(date: &str, minor: i64) -> serde_json::Value {
    json!({"date": date, "amount": {"amount_minor": minor, "currency": "USD"}, "channel": "LinkedIn", "note": "Sponsored posts"})
}

#[tokio::test]
async fn no_spend_entered_is_an_empty_list_never_zero() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "No spend").await;
    let s = fx.service.spend(&cx, &c.key).await.unwrap();
    assert!(s.items.is_empty() && s.total.is_none() && s.burn.is_none());
    assert!(s.budget_planned.is_none());
    assert!(c.spend_total.is_none());
}

#[tokio::test]
async fn the_total_is_one_figure_and_burn_compares_with_the_plan() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Burn").await;
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"budget_planned": {"amount_minor": 500_000, "currency": "USD"}})),
            None,
        )
        .await
        .unwrap();
    for (date, minor) in [("2026-11-02", 120_000), ("2026-11-09", 80_000)] {
        fx.service
            .add_spend(&cx, &c.key, spend(usd(date, minor)))
            .await
            .unwrap();
    }
    let s = fx.service.spend(&cx, &c.key).await.unwrap();
    assert_eq!(
        s.items
            .iter()
            .map(|e| e.date.to_string())
            .collect::<Vec<_>>(),
        ["2026-11-02", "2026-11-09"]
    );
    let total = s.total.as_ref().unwrap();
    assert_eq!(
        (total.currency.as_str(), total.amount_minor),
        ("USD", 200_000)
    );
    let burn = s.burn.as_ref().unwrap();
    assert_eq!(
        (burn.currency.as_str(), burn.spent_minor, burn.planned_minor),
        ("USD", 200_000, Some(500_000))
    );
    assert_eq!(s.other_currency_rows, 0);
    assert_eq!(s.budget_planned.unwrap().amount_minor, 500_000);
    let view = fx.service.campaign(&cx, &c.key).await.unwrap();
    assert_eq!(view.spend_total.unwrap().amount_minor, 200_000);
    assert_eq!(fx.event_count("campaigns.spend.recorded").await, 2);
}

#[tokio::test]
async fn an_edit_appends_to_the_history_and_a_stale_version_conflicts() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "History").await;
    let e = fx
        .service
        .add_spend(&cx, &c.key, spend(usd("2026-11-02", 100_000)))
        .await
        .unwrap();
    assert!(e.history.is_empty());
    let edited = fx
        .service
        .edit_spend(
            &cx,
            &c.key,
            e.id,
            sp(json!({"amount": {"amount_minor": 150_000, "currency": "USD"}, "note": "Corrected invoice"})),
            Some(e.version),
        )
        .await
        .unwrap();
    assert_eq!(edited.amount.amount_minor, 150_000);
    assert_eq!(edited.history.len(), 1);
    assert_eq!(edited.history[0].from["amount_minor"], 100_000);
    assert_eq!(edited.history[0].to["amount_minor"], 150_000);
    assert_eq!(edited.history[0].by.name, "Fictional person");
    assert_eq!(edited.version, version_after(&e));
    // The old version no longer matches.
    assert!(matches!(
        fx.service
            .edit_spend(
                &cx,
                &c.key,
                e.id,
                sp(json!({"channel": "Reddit"})),
                Some(e.version)
            )
            .await,
        Err(CampaignsError::VersionConflict { .. })
    ));
    // An edit that changes nothing writes nothing.
    let same = fx
        .service
        .edit_spend(&cx, &c.key, e.id, sp(json!({"channel": "LinkedIn"})), None)
        .await
        .unwrap();
    assert_eq!(same.history.len(), 1);
    assert_eq!(fx.event_count("campaigns.spend.updated").await, 1);
    let payload: serde_json::Value = fx.events("campaigns.spend.updated").await[0].get("payload");
    assert_eq!(payload["changes"]["amount_minor"]["to"], 150_000);
    assert!(
        !payload.to_string().contains("Corrected invoice"),
        "the note's text never travels in an event"
    );
    assert!(matches!(
        fx.service
            .edit_spend(
                &cx,
                &c.key,
                uuid::Uuid::now_v7(),
                sp(json!({"channel": "x"})),
                None
            )
            .await,
        Err(CampaignsError::NotFound)
    ));
}

fn version_after(e: &wrapt_campaigns_api::SpendEntry) -> wrapt_core::Version {
    e.version.next().unwrap()
}

#[tokio::test]
async fn deleting_removes_the_entry_and_is_recorded() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Delete").await;
    let e = fx
        .service
        .add_spend(&cx, &c.key, spend(usd("2026-11-02", 1_000)))
        .await
        .unwrap();
    fx.service.delete_spend(&cx, &c.key, e.id).await.unwrap();
    assert!(
        fx.service
            .spend(&cx, &c.key)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(fx.event_count("campaigns.spend.deleted").await, 1);
    let payload: serde_json::Value = fx.events("campaigns.spend.deleted").await[0].get("payload");
    assert_eq!(payload["id"], e.id.to_string());
    assert_eq!(
        fx.service
            .delete_spend(&cx, &c.key, e.id)
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
}

#[tokio::test]
async fn agents_cannot_touch_spend_even_with_a_direct_grant() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.draft(&owner, "Agents").await;
    let e = fx
        .service
        .add_spend(&fx.cx(owner), &c.key, spend(usd("2026-11-02", 1_000)))
        .await
        .unwrap();
    let (agent, _) = agent_member(&fx, 1, true);
    assert_eq!(
        fx.service
            .add_spend(&agent, &c.key, spend(usd("2026-11-03", 1)))
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    assert_eq!(
        fx.service
            .edit_spend(
                &agent,
                &c.key,
                e.id,
                sp(json!({"channel": "x"})),
                Some(e.version)
            )
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    assert_eq!(
        fx.service
            .delete_spend(&agent, &c.key, e.id)
            .await
            .unwrap_err(),
        CampaignsError::AgentUnsupported
    );
    let n: i64 = sqlx::query("SELECT count(*) AS n FROM campaigns.spend_entry")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
        .get("n");
    assert_eq!(n, 1);
}

#[tokio::test]
async fn input_is_validated_and_only_editors_write() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Validation").await;
    for body in [
        json!({"date": "2026-11-02", "amount": {"amount_minor": -1, "currency": "USD"}}),
        json!({"date": "2026-11-02", "amount": {"amount_minor": 1, "currency": "usd"}}),
        json!({"date": "2026-11-02", "amount": {"amount_minor": 1, "currency": "USD"}, "invoice_url": "ftp://x"}),
        json!({"date": "2026-11-02", "amount": {"amount_minor": 1, "currency": "USD"}, "note": "x".repeat(2001)}),
    ] {
        assert!(
            matches!(
                fx.service.add_spend(&cx, &c.key, spend(body.clone())).await,
                Err(CampaignsError::Invalid(_))
            ),
            "{body}"
        );
    }
    assert_eq!(
        fx.service
            .add_spend(&fx.cx(member(2)), &c.key, spend(usd("2026-11-02", 1)))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    // A team member edits.
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"team": [member(2).user_id]})),
            None,
        )
        .await
        .unwrap();
    assert!(
        fx.service
            .add_spend(&fx.cx(member(2)), &c.key, spend(usd("2026-11-02", 1)))
            .await
            .is_ok()
    );
}
