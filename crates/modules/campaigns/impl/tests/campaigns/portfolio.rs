//! The portfolio summary (CM7a group B): totals against rows, persons counted once across
//! campaigns, analytics-only members, retractions, spend limited to the range, direction-aware
//! goal attainment, grouping, visibility and the limit.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns::ports::{DealFacts, RevenueState, TouchedPerson};
use wrapt_campaigns_api::{
    CampaignPortfolio, CampaignPortfolioFigures, CampaignRangeQuery, CampaignsError,
    LifecycleCommand, Money,
};

use crate::support::{Fx, cmd, create, member, user};

fn range(v: Value) -> CampaignRangeQuery {
    cmd(v)
}

fn usd(n: i64) -> Money {
    Money {
        amount_minor: n,
        currency: "USD".into(),
    }
}

fn touched(key: &str) -> TouchedPerson {
    TouchedPerson {
        person_key: Some(key.to_owned()),
        converted_at: "2026-10-25T10:00:00Z".parse().unwrap(),
        first_touch_at: "2026-10-21T10:00:00Z".parse().unwrap(),
        last_touch_at: "2026-10-24T10:00:00Z".parse().unwrap(),
        touch_count: 1,
        sourced: true,
        influenced: true,
        last_non_direct: false,
    }
}

fn number(key: &str) -> i64 {
    key.trim_start_matches("MC-").parse().unwrap()
}

async fn set(fx: &Fx, key: &str, assignments: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE campaigns.campaign SET {assignments} WHERE number = $1"
    )))
    .bind(number(key))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn link(fx: &Fx, key: &str, person: &str, basis: &str, retracted: bool) {
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, created_at, last_touch_at, retracted_at) \
         SELECT $1, c.id, $3, $4, $5::timestamptz, $5::timestamptz, CASE WHEN $6 THEN $5::timestamptz END \
         FROM campaigns.campaign c WHERE c.number = $2",
    )
    .bind(Uuid::now_v7())
    .bind(number(key))
    .bind(person)
    .bind(basis)
    .bind("2026-10-20T10:00:00Z")
    .bind(retracted)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn spend(fx: &Fx, key: &str, day: &str, minor: i64, currency: &str) {
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, created_by, created_at, updated_at) \
         SELECT $1, c.id, $3::date, $4, $5, $6, now(), now() FROM campaigns.campaign c WHERE c.number = $2",
    )
    .bind(Uuid::now_v7())
    .bind(number(key))
    .bind(day)
    .bind(minor)
    .bind(currency)
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// A planned and launched campaign with a goal of `target` in `direction`.
async fn live(fx: &Fx, name: &str, target: f64, direction: &str) -> String {
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.planned(&owner, name).await;
    fx.service
        .set_goal(
            &cx,
            &c.key,
            cmd(json!({"metric_key": "MET-1", "target": target, "direction": direction, "due_date": "2026-12-15"})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .act(&cx, &c.key, LifecycleCommand::Launch, None)
        .await
        .unwrap();
    c.key
}

async fn portfolio(fx: &Fx, who: u128, q: Value) -> CampaignPortfolio {
    fx.service
        .portfolio(&fx.cx(member(who)), range(q))
        .await
        .unwrap()
}

fn row<'a>(p: &'a CampaignPortfolio, key: &str) -> &'a CampaignPortfolioFigures {
    &p.rows.iter().find(|r| r.key == key).unwrap().figures
}

fn approx(a: Option<f64>, b: f64) {
    let a = a.unwrap();
    assert!((a - b).abs() < 1e-9, "{a} != {b}");
}

struct World {
    fx: Fx,
    x: String,
    y: String,
    w: String,
    z: String,
}

/// X and Y are webinars, W a PR campaign and Z an event without a goal. The analytics side
/// "touched" P-1 and P-2 for every launched campaign with a goal; the evaluator says 20.
async fn world() -> World {
    let fx = Fx::new().await;
    let x = live(&fx, "X", 100.0, "up").await;
    let y = live(&fx, "Y", 10.0, "down").await;
    let w = live(&fx, "W", 10.0, "up").await;
    set(&fx, &w, "type = 'pr'").await;
    let z = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(
                json!({"name": "Z", "type": "event", "start": "2026-11-15", "end": "2026-11-20"}),
            ),
        )
        .await
        .unwrap()
        .key;
    *fx.touches.people.lock().unwrap() = vec![touched("P-1"), touched("P-2")];
    fx.evaluator.set(Some(20.0));
    *fx.funnel.deals.lock().unwrap() = DealFacts {
        qualified: 1,
        pipeline: vec![usd(900_000)],
        won: 2,
        revenue: RevenueState::Absent,
    };
    // X: its automatic touch of P-2 was retracted; P-3 is linked by hand.
    link(&fx, &x, "P-2", "touch", true).await;
    link(&fx, &x, "P-3", "manual", false).await;
    link(&fx, &y, "P-5", "manual", false).await;
    link(&fx, &z, "P-1", "manual", false).await;
    link(&fx, &z, "P-6", "manual", false).await;
    link(&fx, &z, "P-7", "manual", true).await;
    spend(&fx, &x, "2026-11-05", 10_000, "USD").await;
    spend(&fx, &x, "2026-12-20", 5_000, "USD").await;
    spend(&fx, &y, "2026-11-06", 3_000, "USD").await;
    set(
        &fx,
        &x,
        "budget_planned_minor = 50000, budget_currency = 'USD'",
    )
    .await;
    set(
        &fx,
        &y,
        "budget_planned_minor = 20000, budget_currency = 'USD'",
    )
    .await;
    World { fx, x, y, w, z }
}

#[tokio::test]
async fn totals_are_the_sum_of_the_rows_for_spend_and_budget_and_persons_count_once() {
    let World { fx, x, y, w, z } = world().await;
    let p = portfolio(&fx, 2, json!({"from": "2026-11-01", "to": "2026-11-30"})).await;
    assert_eq!(p.currency.as_deref(), Some("USD"));
    assert_eq!(p.rows.len(), 4);
    // Spend is limited to the range: X's December entry is not in it.
    assert_eq!(row(&p, &x).spend, Some(usd(10_000)));
    assert_eq!(row(&p, &y).spend, Some(usd(3_000)));
    assert_eq!(
        (row(&p, &w).spend.clone(), row(&p, &z).spend.clone()),
        (None, None)
    );
    assert_eq!(p.totals.spend, Some(usd(13_000)));
    assert_eq!(p.totals.budget_planned, Some(usd(70_000)));
    assert_eq!(row(&p, &z).budget_planned, None);
    // Analytics members count without a stored row; X's retracted touch of P-2 does not, a
    // retracted manual link (P-7) does not, a hand-linked person does.
    assert_eq!(row(&p, &x).leads, 2, "P-1 (analytics) and P-3 (manual)");
    assert_eq!(row(&p, &y).leads, 3, "P-1, P-2 and P-5");
    assert_eq!(row(&p, &w).leads, 2);
    assert_eq!(row(&p, &z).leads, 2, "P-1 and P-6");
    // Distinct persons: P-1, P-2, P-3, P-5, P-6; the rows add up to 9.
    assert_eq!(p.totals.leads, 5);
    assert_eq!(row(&p, &x).cost_per_lead, Some(usd(5_000)));
    assert_eq!(row(&p, &y).cost_per_lead, Some(usd(1_000)));
    assert_eq!(row(&p, &w).cost_per_lead, None, "no spend");
    assert_eq!(p.totals.cost_per_lead, Some(usd(2_600)));
    assert_eq!(p.totals.campaigns, 4);
    assert_eq!(p.totals.live, 3);
    assert!(p.caveat.contains("not additive"), "{}", p.caveat);
    // The funnel's pipeline and won stages, per campaign and summed.
    assert_eq!(
        (row(&p, &x).pipeline.clone(), row(&p, &x).won),
        (Some(usd(900_000)), 2)
    );
    assert_eq!(
        (p.totals.pipeline.clone(), p.totals.won),
        (Some(usd(3_600_000)), 8)
    );
}

#[tokio::test]
async fn without_a_range_every_spend_entry_counts() {
    let World { fx, x, .. } = world().await;
    let p = portfolio(&fx, 2, json!({})).await;
    assert_eq!((p.from, p.to), (None, None));
    assert_eq!(row(&p, &x).spend, Some(usd(15_000)));
    assert_eq!(p.totals.spend, Some(usd(18_000)));
}

#[tokio::test]
async fn by_type_groups_deduplicate_inside_a_type_and_goal_attainment_follows_the_direction() {
    let World { fx, x, y, w, z } = world().await;
    let p = portfolio(&fx, 2, json!({})).await;
    let group = |t: &str| {
        p.by_type
            .iter()
            .find(|g| serde_json::to_value(g.kind).unwrap() == t)
            .map(|g| &g.figures)
    };
    let webinar = group("webinar").unwrap();
    assert_eq!(
        (webinar.campaigns, webinar.leads),
        (2, 4),
        "P-1, P-2, P-3, P-5"
    );
    assert_eq!(group("pr").unwrap().leads, 2);
    assert_eq!(group("event").unwrap().leads, 2);
    assert!(
        group("paid_ads").is_none(),
        "types without campaigns are absent"
    );
    // The evaluator says 20 for every goal; X loses the person whose touch was retracted, so its
    // value is 19 and up 100 gives 0.19. Down 10 gives 0.5 (not 1.5), up 10 is capped at 1.5,
    // and a campaign without a goal is left out of the mean.
    approx(row(&p, &x).goal_attainment, 0.19);
    approx(row(&p, &y).goal_attainment, 0.5);
    approx(row(&p, &w).goal_attainment, 1.5);
    assert_eq!(row(&p, &z).goal_attainment, None);
    approx(webinar.goal_attainment, 0.345);
    approx(group("pr").unwrap().goal_attainment, 1.5);
    assert_eq!(group("event").unwrap().goal_attainment, None);
    approx(p.totals.goal_attainment, (0.19 + 0.5 + 1.5) / 3.0);
}

#[tokio::test]
async fn nothing_measurable_gives_no_attainment_and_no_leads_no_cost_per_lead() {
    let fx = Fx::new().await;
    fx.service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Empty", "start": "2026-11-15"})),
        )
        .await
        .unwrap();
    let p = portfolio(&fx, 1, json!({})).await;
    let f = &p.totals;
    assert_eq!((f.campaigns, f.live, f.leads, f.won), (1, 0, 0, 0));
    assert_eq!(
        (f.spend.clone(), f.cost_per_lead.clone(), f.goal_attainment),
        (None, None, None)
    );
    // The calls to the funnel fail: the pipeline is unavailable, never zero.
    fx.funnel
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let p = portfolio(&fx, 1, json!({})).await;
    assert_eq!(p.totals.pipeline, None);
}

#[tokio::test]
async fn the_range_and_filters_select_the_campaigns_and_restricted_ones_are_excluded() {
    let World { fx, x, z, .. } = world().await;
    let secret = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Secret", "type": "event", "start": "2026-11-15", "end": "2026-11-20", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let narrow = portfolio(
        &fx,
        1,
        json!({"from": "2026-11-15", "to": "2026-11-15", "types": ["event"]}),
    )
    .await;
    let keys: Vec<&str> = narrow.rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, [z.as_str(), secret.key.as_str()]);
    let other = portfolio(&fx, 2, json!({"types": ["event"]})).await;
    let keys: Vec<&str> = other.rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(
        keys,
        [z.as_str()],
        "the restricted campaign is absent for a non-member"
    );
    assert_eq!(other.totals.campaigns, 1);
    let owner = portfolio(&fx, 2, json!({"owners": [user(2)]})).await;
    assert!(
        owner.rows.is_empty() && owner.totals.campaigns == 0,
        "{}",
        x
    );
    let far = portfolio(&fx, 2, json!({"from": "2027-06-01", "to": "2027-06-30"})).await;
    assert!(far.rows.is_empty());
}

#[tokio::test]
async fn a_closed_campaign_shows_its_verdict_decision() {
    let fx = Fx::new().await;
    let c = fx
        .service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": "Done", "start": "2026-11-15"})),
        )
        .await
        .unwrap();
    set(
        &fx,
        &c.key,
        "status = 'closed', verdict = '{\"met\": true, \"decision\": \"scale\", \"learn\": \"x\"}'::jsonb",
    )
    .await;
    let p = portfolio(&fx, 1, json!({})).await;
    assert_eq!(p.rows[0].verdict.as_deref(), Some("scale"));
}

#[tokio::test]
async fn the_range_is_ordered_and_bounded_and_more_than_two_hundred_campaigns_are_refused() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for bad in [
        json!({"from": "2026-11-30", "to": "2026-11-01"}),
        json!({"from": "2026-01-01", "to": "2028-03-12"}),
    ] {
        let e = fx.service.portfolio(&cx, range(bad)).await.unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    }
    let first = fx
        .service
        .create(&cx, create(json!({"name": "First", "start": "2026-11-10"})))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO campaigns.campaign (id, number, slug, name, type, owner_id, start_date, created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id) \
         SELECT gen_random_uuid(), 1000 + g, 'bulk-' || g, 'Bulk ' || g, 'webinar', owner_id, DATE '2026-11-11', created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id \
         FROM campaigns.campaign, generate_series(1, 200) g WHERE number = $1",
    )
    .bind(number(&first.key))
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = fx
        .service
        .portfolio(&cx, range(json!({})))
        .await
        .unwrap_err();
    assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    let narrow = fx
        .service
        .portfolio(
            &cx,
            range(json!({"from": "2026-11-10", "to": "2026-11-10"})),
        )
        .await
        .unwrap();
    assert_eq!(narrow.rows.len(), 1);
}

#[tokio::test]
async fn one_person_in_two_campaigns_of_different_types_counts_once_in_the_totals() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut keys = Vec::new();
    for (name, kind) in [("One", "webinar"), ("Two", "event")] {
        let c = fx
            .service
            .create(
                &cx,
                create(
                    json!({"name": name, "type": kind, "start": "2026-11-10", "end": "2026-11-20"}),
                ),
            )
            .await
            .unwrap();
        link(&fx, &c.key, "P-1", "manual", false).await;
        spend(&fx, &c.key, "2026-11-11", 1_000, "USD").await;
        keys.push(c.key);
    }
    let p = portfolio(&fx, 1, json!({})).await;
    assert_eq!(row(&p, &keys[0]).leads + row(&p, &keys[1]).leads, 2);
    assert!(p.by_type.iter().all(|g| g.figures.leads == 1));
    assert_eq!(p.totals.leads, 1);
    assert_eq!(
        p.totals.cost_per_lead,
        Some(usd(2_000)),
        "2000 spent over one person"
    );
}
