//! The company currency (CM7a group A, ADR-0107 as amended): the setting, the write validation,
//! single totals, the admin read of other-currency rows, the module's change endpoint and the
//! correction of closed campaigns.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, NewSpend, SpendPatch};
use wrapt_projects_api::{CurrencyGuard, DEFAULT_PROJECT_ID};

use crate::support::http::Api;
use crate::support::{Fx, admin, cmd, member, patch, user};

fn spend(v: Value) -> NewSpend {
    cmd(v)
}

fn sp(v: Value) -> SpendPatch {
    cmd(v)
}

fn money(minor: i64, currency: &str) -> Value {
    json!({"amount_minor": minor, "currency": currency})
}

fn entry(date: &str, minor: i64, currency: &str) -> Value {
    json!({"date": date, "amount": money(minor, currency)})
}

/// Writes a budget straight into the table, past every check, as an older version could have.
async fn seed_budget(fx: &Fx, key: &str, minor: i64, currency: &str) {
    sqlx::query(
        "UPDATE campaigns.campaign SET budget_planned_minor = $2, budget_currency = $3 WHERE number = $1",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .bind(minor)
    .bind(currency)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// Writes a spend row straight into the table, past every check.
async fn seed_spend(fx: &Fx, key: &str, day: &str, minor: i64, currency: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, created_by, created_at, updated_at) \
         SELECT $1, c.id, $3::date, $4, $5, $6, now(), now() FROM campaigns.campaign c WHERE c.number = $2",
    )
    .bind(id)
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .bind(day)
    .bind(minor)
    .bind(currency)
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn lead(fx: &Fx, campaign: &Uuid, person: &str) {
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, company_key, basis, created_at, last_touch_at) \
         VALUES ($1, $2, $3, NULL, 'touch', $4::timestamptz, $4::timestamptz)",
    )
    .bind(Uuid::now_v7())
    .bind(campaign)
    .bind(person)
    .bind("2026-11-02T10:00:00Z")
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn mismatch(e: CampaignsError) -> String {
    match e {
        CampaignsError::CurrencyMismatch { pointer } => pointer,
        other => panic!("not a currency mismatch: {other:?}"),
    }
}

#[tokio::test]
async fn the_setting_defaults_to_usd_and_checks_the_shape() {
    let fx = Fx::new().await;
    assert_eq!(fx.deps.settings.get(&wrapt_campaigns::CURRENCY), "USD");
    let spec = fx
        .deps
        .settings
        .registry()
        .get("campaigns.currency")
        .unwrap()
        .clone();
    for bad in ["usd", "US", "USDX", "U5D", ""] {
        assert!(spec.decode(&json!(bad)).is_err(), "{bad}");
    }
    assert!(spec.decode(&json!("EUR")).is_ok());
    assert!(spec.decode(&json!(5)).is_err());
}

#[tokio::test]
async fn a_budget_in_another_currency_is_refused_on_create_and_patch() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let e = fx
        .service
        .create(
            &cx,
            crate::support::create(json!({"name": "Eur", "budget_planned": money(100, "EUR")})),
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/budget_planned/currency");
    let ok = fx
        .service
        .create(
            &cx,
            crate::support::create(json!({"name": "Usd", "budget_planned": money(100, "USD")})),
        )
        .await
        .unwrap();
    let e = fx
        .service
        .update(
            &cx,
            &ok.key,
            patch(json!({"budget_planned": money(100, "GBP")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/budget_planned/currency");
    // The unchanged budget stays and a null clears it.
    let c = fx.service.campaign(&cx, &ok.key).await.unwrap();
    assert_eq!(c.budget_planned.unwrap().currency, "USD");
    fx.service
        .update(&cx, &ok.key, patch(json!({"budget_planned": null})), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn spend_follows_the_setting_on_create_and_patch() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Spend").await;
    let e = fx
        .service
        .add_spend(&cx, &c.key, spend(entry("2026-11-02", 500, "EUR")))
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/amount/currency");
    let usd = fx
        .service
        .add_spend(&cx, &c.key, spend(entry("2026-11-02", 500, "USD")))
        .await
        .unwrap();
    // A patch that sets another currency is refused.
    let e = fx
        .service
        .edit_spend(
            &cx,
            &c.key,
            usd.id,
            sp(json!({"amount": money(500, "EUR")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/amount/currency");
    // With the project at EUR, USD is refused and EUR accepted.
    fx.set_project_currency(DEFAULT_PROJECT_ID, "EUR").await;
    let e = fx
        .service
        .add_spend(&cx, &c.key, spend(entry("2026-11-03", 700, "USD")))
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/amount/currency");
    fx.service
        .add_spend(&cx, &c.key, spend(entry("2026-11-03", 700, "EUR")))
        .await
        .unwrap();
    let e = fx
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"budget_planned": money(1, "USD")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/budget_planned/currency");
}

#[tokio::test]
async fn totals_are_single_figures_and_other_currency_rows_are_counted() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.draft(&owner, "Totals").await;
    let none = fx.service.spend(&cx, &c.key).await.unwrap();
    assert!(none.total.is_none() && none.burn.is_none() && none.other_currency_rows == 0);
    assert!(
        fx.service
            .campaign(&cx, &c.key)
            .await
            .unwrap()
            .spend_total
            .is_none()
    );
    fx.service
        .update(
            &cx,
            &c.key,
            patch(json!({"budget_planned": money(500_000, "USD")})),
            None,
        )
        .await
        .unwrap();
    for (d, m) in [("2026-11-02", 120_000), ("2026-11-09", 80_000)] {
        fx.service
            .add_spend(&cx, &c.key, spend(entry(d, m, "USD")))
            .await
            .unwrap();
    }
    seed_spend(&fx, &c.key, "2026-11-05", 9_000, "EUR").await;
    seed_spend(&fx, &c.key, "2026-11-06", 1_000, "GBP").await;
    let s = fx.service.spend(&cx, &c.key).await.unwrap();
    assert_eq!(s.items.len(), 4, "every entry stays listed");
    let total = s.total.unwrap();
    assert_eq!(
        (total.amount_minor, total.currency.as_str()),
        (200_000, "USD")
    );
    let burn = s.burn.unwrap();
    assert_eq!(
        (burn.currency.as_str(), burn.spent_minor, burn.planned_minor),
        ("USD", 200_000, Some(500_000))
    );
    assert_eq!(s.other_currency_rows, 2);
    let view = fx.service.campaign(&cx, &c.key).await.unwrap();
    assert_eq!(view.spend_total.unwrap().amount_minor, 200_000);
    assert_eq!(
        fx.headline(&cx, &c.key).await.spend.unwrap().amount_minor,
        200_000
    );
    // A budget in another currency is not a plan in the company currency.
    seed_budget(&fx, &c.key, 9_999, "EUR").await;
    let s = fx.service.spend(&cx, &c.key).await.unwrap();
    assert_eq!(s.burn.unwrap().planned_minor, None);
}

#[tokio::test]
async fn cost_per_lead_follows_spend_and_results() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Costed").await;
    let h = fx.headline(&cx, &c.key).await;
    assert!(h.spend.is_none() && h.cost_per_lead.is_none());
    fx.service
        .add_spend(&cx, &c.key, spend(entry("2026-11-02", 1000, "USD")))
        .await
        .unwrap();
    // Spend and no lead.
    assert!(fx.headline(&cx, &c.key).await.cost_per_lead.is_none());
    // A row in another currency changes nothing once leads exist.
    seed_spend(&fx, &c.key, "2026-11-03", 5, "EUR").await;
    lead(&fx, &c.id.as_uuid(), "P-1").await;
    lead(&fx, &c.id.as_uuid(), "P-2").await;
    let h = fx.headline(&cx, &c.key).await;
    assert_eq!(h.leads, 2);
    assert_eq!(
        h.cost_per_lead.map(|m| (m.amount_minor, m.currency)),
        Some((500, "USD".into()))
    );
}

#[tokio::test]
async fn an_admin_aligns_foreign_rows_of_a_closed_campaign_and_a_member_cannot() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.draft(&owner, "Old").await;
    let id = seed_spend(&fx, &c.key, "2026-10-02", 700, "EUR").await;
    seed_budget(&fx, &c.key, 9_000, "EUR").await;
    fx.force_status(&c.key, "closed").await;
    let own = fx.cx(owner.clone());
    // The owner cannot edit a closed campaign, foreign row or not.
    let e = fx
        .service
        .edit_spend(
            &own,
            &c.key,
            id,
            sp(json!({"amount": money(800, "USD")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::Closed);
    let e = fx
        .service
        .update(
            &own,
            &c.key,
            patch(json!({"budget_planned": money(9_000, "USD")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::Closed);
    let boss = fx.cx(admin(9));
    // An admin may not use the exception for anything but the currency alignment.
    let e = fx
        .service
        .edit_spend(&boss, &c.key, id, sp(json!({"note": "x"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::Closed);
    let e = fx
        .service
        .update(&boss, &c.key, patch(json!({"name": "New name"})), None)
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::Closed);
    // Aligning is still bound to the company currency.
    let e = fx
        .service
        .edit_spend(
            &boss,
            &c.key,
            id,
            sp(json!({"amount": money(800, "EUR")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/amount/currency");
    let fixed = fx
        .service
        .edit_spend(
            &boss,
            &c.key,
            id,
            sp(json!({"amount": money(800, "USD")})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fixed.amount.currency, "USD");
    assert_eq!(fixed.history.len(), 1, "the change is in the history");
    fx.service
        .update(
            &boss,
            &c.key,
            patch(json!({"budget_planned": money(9_000, "USD")})),
            None,
        )
        .await
        .unwrap();
    // Now the row is in the company currency: closed again for everyone.
    let e = fx
        .service
        .edit_spend(
            &boss,
            &c.key,
            id,
            sp(json!({"amount": money(900, "USD")})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::Closed);
}

const CURRENCY: &str = "/api/v1/campaigns/currency";
const CHANGE: &str = "/api/v1/campaigns/currency:change";

#[tokio::test]
async fn the_currency_read_shows_a_member_the_code_and_an_admin_the_other_rows() {
    let api = Api::new().await;
    let c = api.fx.draft(&member(1), "Mixed").await;
    seed_budget(&api.fx, &c.key, 9_000, "EUR").await;
    let id = seed_spend(&api.fx, &c.key, "2026-10-02", 700, "EUR").await;
    let r = api.get("tok-ann", CURRENCY, CURRENCY).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body,
        json!({"currency": "USD", "other_currency_rows": null})
    );
    let r = api.get("tok-admin", CURRENCY, CURRENCY).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["currency"], "USD");
    let rows = &r.body["other_currency_rows"];
    assert_eq!(rows["truncated"], false);
    assert_eq!(
        rows["campaigns"],
        json!([{"key": c.key, "name": "Mixed", "budget": money(9_000, "EUR")}])
    );
    assert_eq!(
        rows["spend"],
        json!([{"campaign_key": c.key, "spend_id": id, "date": "2026-10-02", "amount": money(700, "EUR")}])
    );
    // An agent reads the code only.
    let r = api.get("tok-agent", CURRENCY, CURRENCY).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["other_currency_rows"].is_null());
}

#[tokio::test]
async fn the_admin_list_hides_restricted_campaigns_and_stops_at_200() {
    let api = Api::new().await;
    let c = api.fx.draft(&member(1), "Many").await;
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, created_by, created_at, updated_at) \
         SELECT gen_random_uuid(), c.id, '2026-10-02', g, 'EUR', $2, now(), now() FROM campaigns.campaign c, generate_series(1, 201) g WHERE c.number = $1",
    )
    .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .bind(user(1).as_uuid())
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    let r = api.get("tok-admin", CURRENCY, CURRENCY).await;
    let rows = &r.body["other_currency_rows"];
    assert_eq!(rows["spend"].as_array().unwrap().len(), 200);
    assert_eq!(rows["truncated"], true);
    // A restricted campaign the admin cannot read is not listed.
    sqlx::query("UPDATE campaigns.campaign SET visibility = 'restricted' WHERE number = $1")
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let r = api.get("tok-admin", CURRENCY, CURRENCY).await;
    let rows = &r.body["other_currency_rows"];
    assert_eq!(rows["spend"].as_array().unwrap().len(), 0);
    assert_eq!(rows["truncated"], false);
}

/// B3: the deprecated change forwards to the registry for the caller's project, so the guards
/// apply there; the answer keeps its shape.
#[tokio::test]
async fn the_deprecated_change_forwards_to_the_registry() {
    let api = Api::new().await;
    let body = || Some(json!({"currency": "EUR"}));
    let r = api
        .send("tok-ann", "POST", CHANGE, CHANGE, &[], body())
        .await;
    assert_eq!(
        (r.status, r.module()),
        (403, "campaigns.not_admin"),
        "{}",
        r.body
    );
    let r = api
        .send("tok-agent", "POST", CHANGE, CHANGE, &[], body())
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    // The shape is checked.
    for bad in ["eur", "EU", "EURO"] {
        let r = api
            .send(
                "tok-admin",
                "POST",
                CHANGE,
                CHANGE,
                &[],
                Some(json!({"currency": bad})),
            )
            .await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{bad}: {}",
            r.body
        );
    }
    assert!(api.fx.change.calls.lock().unwrap().is_empty());
    // The registry refuses while a module holds amounts: the old conflict code answers.
    *api.fx.change.refuse.lock().unwrap() =
        Some(wrapt_projects_api::ProjectsError::CurrencyHasAmounts {
            module: "campaigns".to_owned(),
            reason: "1 budget".to_owned(),
        });
    let r = api
        .send("tok-admin", "POST", CHANGE, CHANGE, &[], body())
        .await;
    assert_eq!(
        (r.status, r.module()),
        (409, "campaigns.currency_rows_differ"),
        "{}",
        r.body
    );
    assert_eq!(project_currency(&api.fx).await, "USD");
    // Accepted: the registry changed the project's currency, and the answer shows it.
    *api.fx.change.refuse.lock().unwrap() = None;
    let r = api
        .send("tok-admin", "POST", CHANGE, CHANGE, &[], body())
        .await;
    assert_eq!(
        (r.status, r.body["currency"].as_str()),
        (200, Some("EUR")),
        "{}",
        r.body
    );
    assert_eq!(
        api.fx.change.calls.lock().unwrap().last().cloned(),
        Some((DEFAULT_PROJECT_ID, "EUR".to_owned()))
    );
    let r = api.get("tok-ann", CURRENCY, CURRENCY).await;
    assert_eq!(r.body["currency"], "EUR");
}

async fn project_currency(fx: &Fx) -> String {
    sqlx::query_scalar("SELECT currency FROM projects.project WHERE id = $1")
        .bind(DEFAULT_PROJECT_ID)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_http_write_errors_carry_the_code_and_the_pointer() {
    let api = Api::new().await;
    let c = api.fx.draft(&member(1), "Http").await;
    let uri = format!("/api/v1/campaigns/{}/spend", c.key);
    let r = api
        .send(
            "tok-ann",
            "POST",
            "/api/v1/campaigns/{key}/spend",
            &uri,
            &[],
            Some(entry("2026-11-02", 1, "EUR")),
        )
        .await;
    assert_eq!(
        (r.status, r.code(), r.module()),
        (422, "validation_failed", "campaigns.currency_mismatch")
    );
    assert_eq!(
        r.body["errors"][0]["pointer"], "/amount/currency",
        "{}",
        r.body
    );
    let uri = format!("/api/v1/campaigns/{}", c.key);
    let got = api.get("tok-ann", "/api/v1/campaigns/{key}", &uri).await;
    let tag = got.header("etag").to_owned();
    let r = api
        .send(
            "tok-ann",
            "PATCH",
            "/api/v1/campaigns/{key}",
            &uri,
            &[("if-match", &tag)],
            Some(json!({"budget_planned": money(5, "EUR")})),
        )
        .await;
    assert_eq!(
        (r.status, r.module()),
        (422, "campaigns.currency_mismatch"),
        "{}",
        r.body
    );
    assert_eq!(r.body["errors"][0]["pointer"], "/budget_planned/currency");
}

#[tokio::test]
async fn the_admin_can_preview_the_rows_against_another_currency() {
    let api = Api::new().await;
    let c = api.fx.draft(&member(1), "Preview").await;
    seed_budget(&api.fx, &c.key, 9_000, "EUR").await;
    let uri = format!("{CURRENCY}?currency=EUR");
    let r = api.get("tok-admin", CURRENCY, &uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body["currency"], "USD",
        "the answer is still the project currency"
    );
    assert!(
        r.body["other_currency_rows"]["campaigns"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let uri = format!("{CURRENCY}?currency=GBP");
    let r = api.get("tok-admin", CURRENCY, &uri).await;
    assert_eq!(
        r.body["other_currency_rows"]["campaigns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // A member gets no rows; a malformed preview is refused.
    let r = api.get("tok-ann", CURRENCY, &uri).await;
    assert!(r.body["other_currency_rows"].is_null());
    let uri = format!("{CURRENCY}?currency=eur");
    let r = api.get("tok-admin", CURRENCY, &uri).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{}",
        r.body
    );
}

/// PJ6 M6: while the registry holds the project's currency lock (a change in progress), a spend
/// write waits for it and then reads the currency as the change left it.
#[tokio::test]
async fn a_spend_write_waits_for_a_change_in_progress_and_sees_the_new_currency() {
    let fx = Fx::new().await;
    let c = fx.draft(&member(1), "Spend").await;
    let mut change = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(wrapt_projects_api::currency_lock_name(DEFAULT_PROJECT_ID))
        .execute(&mut *change)
        .await
        .unwrap();
    let (service, cx, key) = (fx.service.clone(), fx.cx(member(1)), c.key.clone());
    let write = tokio::spawn(async move {
        service
            .add_spend(&cx, &key, spend(entry("2026-11-03", 5000, "USD")))
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(!write.is_finished(), "the write should wait for the change");
    // The change commits: the project is in EUR from now on.
    sqlx::query("UPDATE projects.project SET currency = 'EUR' WHERE id = $1")
        .bind(DEFAULT_PROJECT_ID)
        .execute(&mut *change)
        .await
        .unwrap();
    change.commit().await.unwrap();
    let done = tokio::time::timeout(std::time::Duration::from_secs(20), write)
        .await
        .expect("the write finishes once the change is over")
        .unwrap();
    assert!(
        matches!(done, Err(CampaignsError::CurrencyMismatch { .. })),
        "{done:?}"
    );
    assert_eq!(
        fx.service
            .spend(&fx.cx(member(1)), &c.key)
            .await
            .unwrap()
            .items
            .len(),
        0
    );
}

/// B1: the company currency of Campaigns is the project's, read from the registry's row, with
/// isolation off.
#[tokio::test]
async fn the_company_currency_is_the_projects_with_isolation_off() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    fx.set_project_currency(DEFAULT_PROJECT_ID, "EUR").await;
    // The old setting is not read any more.
    assert_eq!(fx.deps.settings.get(&wrapt_campaigns::CURRENCY), "USD");
    let e = fx
        .service
        .create(
            &cx,
            crate::support::create(json!({"name": "Usd", "budget_planned": money(100, "USD")})),
        )
        .await
        .unwrap_err();
    assert_eq!(mismatch(e), "/budget_planned/currency");
    let c = fx
        .service
        .create(
            &cx,
            crate::support::create(json!({"name": "Eur", "budget_planned": money(100, "EUR")})),
        )
        .await
        .unwrap();
    fx.service
        .add_spend(&cx, &c.key, spend(entry("2026-11-02", 500, "EUR")))
        .await
        .unwrap();
    let s = fx.service.spend(&cx, &c.key).await.unwrap();
    assert_eq!(s.total.unwrap().currency, "EUR");
    assert_eq!(s.burn.unwrap().planned_minor, Some(100));
    let view = fx.service.campaign(&cx, &c.key).await.unwrap();
    assert_eq!(view.spend_total.unwrap().currency, "EUR");
    assert_eq!(
        fx.service.currency(&cx, None).await.unwrap().currency,
        "EUR"
    );
}

/// A registry row that is missing is an error, never the setting.
#[tokio::test]
async fn a_project_with_no_registry_row_is_unavailable() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.draft(&owner, "Orphan").await;
    sqlx::raw_sql("ALTER TABLE campaigns.campaign DROP CONSTRAINT IF EXISTS campaign_project_fk")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE campaigns.campaign SET project_id = $2 WHERE number = $1")
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .bind(Uuid::now_v7())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let e = fx
        .service
        .add_spend(&fx.cx(owner), &c.key, spend(entry("2026-11-02", 5, "USD")))
        .await
        .unwrap_err();
    assert!(matches!(e, CampaignsError::Unavailable), "{e:?}");
}

/// The guard counts the project's amounts: budgets, spend, partner fees and value given, closed
/// and deleted campaigns included, and nothing of another project.
#[tokio::test]
async fn the_guard_blocks_while_the_project_holds_amounts() {
    let fx = Fx::new().await;
    let guard =
        wrapt_campaigns::CampaignsCurrencyGuard::new(fx.deps.db.clone(), fx.deps.clock.clone());
    assert_eq!(guard.module(), "campaigns");
    let blocks = |p: Uuid| {
        let g = &guard;
        async move { g.blocks_change(p).await.unwrap() }
    };
    let owner = member(1);
    assert!(blocks(DEFAULT_PROJECT_ID).await.is_none(), "nothing yet");
    let c = fx.draft(&owner, "Amounts").await;
    assert!(
        blocks(DEFAULT_PROJECT_ID).await.is_none(),
        "a draft with no amount"
    );
    let number = c.key.trim_start_matches("MC-").parse::<i64>().unwrap();

    // A budget, on a closed campaign.
    seed_budget(&fx, &c.key, 100, "USD").await;
    fx.force_status(&c.key, "closed").await;
    let reason = blocks(DEFAULT_PROJECT_ID).await.unwrap();
    assert_eq!(reason.module, "campaigns");
    assert!(!reason.detail.is_empty());
    // Another project's change is not blocked by it.
    let (halcyon, _) = fx.two_projects().await;
    assert!(blocks(halcyon).await.is_none());
    sqlx::query("UPDATE campaigns.campaign SET budget_planned_minor = NULL, budget_currency = NULL WHERE number = $1")
        .bind(number).execute(fx.test.admin()).await.unwrap();
    assert!(blocks(DEFAULT_PROJECT_ID).await.is_none());

    // A spend entry, on a soft-deleted campaign.
    seed_spend(&fx, &c.key, "2026-11-02", 5, "USD").await;
    sqlx::query("UPDATE campaigns.campaign SET deleted_at = now() WHERE number = $1")
        .bind(number)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(blocks(DEFAULT_PROJECT_ID).await.is_some());
    sqlx::query("DELETE FROM campaigns.spend_entry")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(blocks(DEFAULT_PROJECT_ID).await.is_none());

    // A partner's fee, then its value given.
    for column in ["fee", "value_given"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO campaigns.partner (id, campaign_id, stage, stage_since, {column}_minor, {column}_currency, created_at, created_by, updated_at, updated_by) \
             SELECT $1, c.id, 'researching', '2026-11-01', 7, 'USD', now(), $3, now(), $3 FROM campaigns.campaign c WHERE c.number = $2"
        )))
        .bind(Uuid::now_v7())
        .bind(number)
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
        assert!(blocks(DEFAULT_PROJECT_ID).await.is_some(), "{column}");
        sqlx::query("DELETE FROM campaigns.partner")
            .execute(fx.test.admin())
            .await
            .unwrap();
        assert!(blocks(DEFAULT_PROJECT_ID).await.is_none(), "{column} gone");
    }
}

/// PJ6 M6: an administrator viewing one project sees only that project's rows to correct, not
/// another project's valid budgets and spend in its own currency.
#[tokio::test]
async fn the_other_currency_rows_are_those_of_the_requested_project() {
    let fx = Fx::new().await;
    let (a, b) = fx.two_projects().await;
    fx.set_project_currency(b, "EUR").await;
    let who = crate::support::member_in(1, &[a, b]);
    let cx = fx.cx(crate::support::admin_all(9));
    let mut keys = Vec::new();
    for (project, name, currency) in [
        ("halcyon", "Usd one", "USD"),
        ("meridian", "Eur one", "EUR"),
    ] {
        let c = fx
            .service
            .create(
                &fx.cx(who.clone()),
                crate::support::create(json!({"name": name, "project": project})),
            )
            .await
            .unwrap();
        seed_budget(&fx, &c.key, 1_000, currency).await;
        seed_spend(&fx, &c.key, "2026-11-02", 500, currency).await;
        keys.push(c.key);
    }
    let rows = |project: &'static str| {
        let (fx, cx) = (&fx, &cx);
        async move {
            let s = wrapt_campaigns::testkit::service_in_project(fx.deps.clone(), Some(project));
            s.currency(cx, None)
                .await
                .unwrap()
                .other_currency_rows
                .unwrap()
        }
    };
    for project in ["halcyon", "meridian"] {
        let r = rows(project).await;
        assert!(r.campaigns.is_empty(), "{project}: {:?}", r.campaigns);
        assert!(r.spend.is_empty(), "{project}: {:?}", r.spend);
    }
    // A preview against another currency lists the project's own rows only.
    let s = wrapt_campaigns::testkit::service_in_project(fx.deps.clone(), Some("halcyon"));
    let r = s
        .currency(&cx, Some("GBP".to_owned()))
        .await
        .unwrap()
        .other_currency_rows
        .unwrap();
    assert_eq!(r.campaigns.len(), 1);
    assert_eq!(r.campaigns[0].key, keys[0]);
    assert_eq!(r.spend.len(), 1);
}
