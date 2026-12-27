//! The CRM's currency is its project's (ADR-0112 "Currency", PJ6 T5, review answers B1 and M6):
//! pricing and the pipeline view read the registry's currency of the pipeline's project, the guard
//! blocks a change while the project has priced deals, and a deal write is ordered against a
//! currency change. Needs `WRAPT_TEST_DATABASE_URL`.

use std::time::Duration;

use serde_json::json;
use uuid::Uuid;
use wrapt_crm_api::CrmError;
use wrapt_projects_api::{CurrencyGuard, DEFAULT_PROJECT_ID};

use crate::pricing_deals::{patch, with_offer};
use crate::support::{Fx, member, per_unit_price};

fn code_of(e: &CrmError) -> String {
    match e {
        CrmError::Invalid(errors) => errors[0].code.clone(),
        other => panic!("expected field errors, got {other:?}"),
    }
}

/// B1: with isolation off, the currency pricing and the pipeline view use is the Default
/// project's registry currency, not the pipeline's column.
#[tokio::test]
async fn the_pipelines_currency_is_the_projects_with_isolation_off() {
    let fx = with_offer().await;
    let mut euro = per_unit_price("price_eur", "prod_team", 4000, "month");
    euro.currency = "eur".to_owned();
    euro.currencies = vec!["eur".to_owned()];
    fx.catalog.put(euro);
    let cx = fx.cx(member(1));
    // In USD (the registry's Default) the euro price is not offered.
    let e = patch(&fx, "D-1", json!({"price_id": "price_eur"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
    let in_usd = fx.service.pipeline_currencies(&cx).await.unwrap();
    assert!(!in_usd.is_empty() && in_usd.iter().all(|p| p.currency == "USD"));
    // The registry changes the Default project to EUR; the pipeline stores no currency (CP3b),
    // so every pipeline follows.
    fx.set_project_currency(DEFAULT_PROJECT_ID, "EUR").await;
    let in_eur = fx.service.pipeline_currencies(&cx).await.unwrap();
    assert!(
        in_eur.iter().all(|p| p.currency == "EUR"),
        "{:?}",
        in_eur.iter().map(|p| &p.currency).collect::<Vec<_>>()
    );
    let dropped: i64 = fx
        .scalar(
            "SELECT count(*) FROM information_schema.columns \
             WHERE table_schema = 'crm' AND table_name = 'pipeline' AND column_name = 'currency'",
        )
        .await;
    assert_eq!(dropped, 0, "CP3b dropped crm.pipeline.currency");
    let d = patch(&fx, "D-1", json!({"price_id": "price_eur"}))
        .await
        .unwrap();
    assert_eq!(d.price.unwrap().price_id, "price_eur");
    // The dollar price is now the one that is not offered.
    let e = patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
}

/// A pipeline whose project the registry does not know has no currency: an error, never a guess.
#[tokio::test]
async fn a_project_with_no_registry_row_is_unavailable() {
    let fx = Fx::new().await;
    sqlx::raw_sql("ALTER TABLE crm.pipeline DROP CONSTRAINT IF EXISTS pipeline_project_fk")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE crm.pipeline SET project_id = $1")
        .bind(Uuid::now_v7())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let e = fx
        .service
        .pipeline_currencies(&fx.cx(member(1)))
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Unavailable);
}

fn guard(fx: &Fx) -> wrapt_crm::CrmCurrencyGuard {
    wrapt_crm::CrmCurrencyGuard::new(fx.deps.db.clone(), fx.deps.clock.clone())
}

/// The guard counts priced deals and deals with a value inside the project's pipelines, and
/// nothing of another project.
#[tokio::test]
async fn the_guard_blocks_while_the_project_has_priced_deals() {
    let fx = with_offer().await;
    let g = guard(&fx);
    assert_eq!(g.module(), "crm");
    // A deal with no price has no value (CP3c); give the fixture's deal a typed one.
    let valued: i64 = fx
        .scalar("SELECT count(*) FROM crm.deal WHERE value_cents IS NOT NULL")
        .await;
    assert_eq!(valued, 0, "the fixture's deal has no value");
    patch(&fx, "D-1", json!({"value_cents": 510_000}))
        .await
        .unwrap();
    assert!(g.blocks_change(DEFAULT_PROJECT_ID).await.unwrap().is_some());
    sqlx::query("UPDATE crm.deal SET value_cents = NULL, value_one_time_cents = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(g.blocks_change(DEFAULT_PROJECT_ID).await.unwrap().is_none());
    // A price snapshot.
    patch(&fx, "D-1", json!({"price_id": "price_team"}))
        .await
        .unwrap();
    let reason = g.blocks_change(DEFAULT_PROJECT_ID).await.unwrap().unwrap();
    assert_eq!(reason.module, "crm");
    assert!(!reason.detail.is_empty());
    // Another project is not blocked by it.
    let (halcyon, _) = fx.two_projects().await;
    assert!(g.blocks_change(halcyon).await.unwrap().is_none());
    sqlx::query("DELETE FROM crm.deal_price")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE crm.deal SET value_cents = NULL, value_one_time_cents = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(g.blocks_change(DEFAULT_PROJECT_ID).await.unwrap().is_none());
    // A value alone, with no snapshot.
    sqlx::query("UPDATE crm.deal SET value_cents = 12000")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(g.blocks_change(DEFAULT_PROJECT_ID).await.unwrap().is_some());
    sqlx::query("UPDATE crm.deal SET value_cents = NULL, value_one_time_cents = 500")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(g.blocks_change(DEFAULT_PROJECT_ID).await.unwrap().is_some());
}

/// M6: while the registry holds the project's currency lock (a change in progress), a deal write
/// waits for it and then reads the currency as the change left it.
#[tokio::test]
async fn a_deal_write_waits_for_a_currency_change_and_sees_the_new_currency() {
    let fx = with_offer().await;
    let mut change = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(wrapt_projects_api::currency_lock_name(DEFAULT_PROJECT_ID))
        .execute(&mut *change)
        .await
        .unwrap();
    let service = fx.service.clone();
    let cx = fx.cx(member(1));
    let write = tokio::spawn(async move {
        service
            .update_deal(
                &cx,
                "D-1",
                crate::support::cmd(json!({"price_id": "price_team"})),
                None,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!write.is_finished(), "the write should wait for the change");
    sqlx::query("UPDATE projects.project SET currency = 'EUR' WHERE id = $1")
        .bind(DEFAULT_PROJECT_ID)
        .execute(&mut *change)
        .await
        .unwrap();
    change.commit().await.unwrap();
    let done = tokio::time::timeout(Duration::from_secs(20), write)
        .await
        .expect("the write finishes once the change is over")
        .unwrap();
    // The dollar price is not offered in a euro project.
    assert_eq!(code_of(&done.unwrap_err()), "crm.price_not_offered");
}

/// CP3a proved nothing reads or writes `crm.pipeline.currency`; CP3b dropped it. On the real
/// schema, provisioning a euro project and every read and write on its pipeline work.
#[tokio::test]
async fn a_euro_project_works_on_the_schema_without_the_pipeline_currency_column() {
    use wrapt_crm_api::PricingRule;

    use crate::pricing_deals::rule;
    use crate::support::member_in;

    let fx = Fx::new().await;
    let (halcyon, _) = fx.two_projects().await;
    fx.set_project_currency(halcyon, "EUR").await;
    let mut euro = per_unit_price("price_eur", "prod_team", 4000, "month");
    euro.currency = "eur".to_owned();
    euro.currencies = vec!["eur".to_owned()];
    fx.catalog.put(euro);

    // Provisioning (the consumer) writes no currency.
    fx.project_created(halcyon, "halcyon", "EUR").await;
    fx.drain().await;
    let n: i64 = fx
        .scalar("SELECT count(*) FROM crm.pipeline WHERE slug = 'sales-halcyon'")
        .await;
    assert_eq!(n, 1);

    let boss = fx
        .cx(crate::support::admin(9)
            .with_projects(wrapt_core::principal::ProjectSet::list([halcyon])));
    let user = fx.cx(member_in(1, &[halcyon]));
    let pipelines = fx.service.pipelines(&user).await.unwrap();
    let sales = pipelines
        .iter()
        .find(|p| p.slug == "sales-halcyon")
        .expect("the provisioned pipeline");
    assert_eq!(sales.slug, "sales-halcyon");
    let currencies = fx.service.pipeline_currencies(&user).await.unwrap();
    assert!(
        currencies
            .iter()
            .any(|p| p.slug == "sales-halcyon" && p.currency == "EUR"),
        "{currencies:?}"
    );
    // Seen across projects (the Campaigns funnel's view), each pipeline keeps its own project's
    // currency: the Default project's stays USD beside the euro one.
    let everywhere = fx
        .service
        .pipeline_currencies(&fx.cx(crate::support::admin(9)))
        .await
        .unwrap();
    let of = |slug: &str| {
        everywhere
            .iter()
            .find(|p| p.slug == slug)
            .map(|p| p.currency.clone())
    };
    assert_eq!(of("sales").as_deref(), Some("USD"), "{everywhere:?}");
    assert_eq!(
        of("sales-halcyon").as_deref(),
        Some("EUR"),
        "{everywhere:?}"
    );

    // A stripe rule, a preview and a recompute.
    let mut body =
        rule(json!([{"product_id": "prod_team", "price_id": null, "quantity_one": true}]));
    body["pricing"]["counted_field"] = json!(null);
    let pricing: PricingRule = crate::support::cmd(body["pricing"].clone());
    let preview = fx
        .service
        .preview_pricing(&boss, "sales-halcyon", pricing)
        .await
        .unwrap();
    assert_eq!(preview.open, 0);
    fx.service
        .update_pipeline(&boss, "sales-halcyon", crate::support::cmd(body), None)
        .await
        .unwrap();

    // A deal in the project: price pick, board, move.
    let key = fx
        .service
        .create_company(
            &user,
            crate::support::cmd(json!({
                "name": "Kestrel Robotics", "project": "halcyon",
                "deal": {}
            })),
        )
        .await
        .unwrap();
    let deal_key = key.deal.expect("the company's deal").key;
    let picked = fx
        .service
        .update_deal(
            &user,
            &deal_key,
            crate::support::cmd(json!({"price_id": "price_eur"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(picked.value_cents, Some(4000));
    let board = fx
        .service
        .board(&user, "sales-halcyon", None, None)
        .await
        .unwrap();
    assert_eq!(board.stages[0].total_cents, 4000);
    fx.service
        .move_deal(
            &user,
            &deal_key,
            crate::support::cmd(json!({"stage": "demo"})),
            None,
        )
        .await
        .unwrap();

    // The currency guard counts the priced deal.
    assert!(guard(&fx).blocks_change(halcyon).await.unwrap().is_some());
    // A dollar price is not offered in the euro project.
    fx.catalog
        .put(per_unit_price("price_usd", "prod_team", 5000, "month"));
    let e = fx
        .service
        .update_deal(
            &user,
            &deal_key,
            crate::support::cmd(json!({"price_id": "price_usd"})),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(code_of(&e), "crm.price_not_offered");
}
