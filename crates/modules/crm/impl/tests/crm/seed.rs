//! The CRM seed (CC4 H2, D20): the mockup's companies through the service, once.

use serde_json::json;

use crate::support::{Fx, Script, admin, cmd};

async fn counts(fx: &Fx) -> [i64; 6] {
    [
        fx.count("company").await,
        fx.count("deal").await,
        fx.count("person").await,
        fx.count("person_email").await,
        fx.count("affiliation").await,
        fx.scalar("SELECT coalesce(sum(version), 0)::bigint FROM crm.deal")
            .await,
    ]
}

/// A rule that somebody has already saved is theirs: the demo data does not replace it.
#[tokio::test]
async fn the_seed_keeps_a_pricing_rule_that_somebody_has_changed() {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    let cx = fx.cx(admin(1));
    let before = fx.service.pipeline(&cx, "sales").await.unwrap();
    let chosen = fx
        .service
        .update_pipeline(
            &cx,
            "sales",
            cmd(json!({"pricing": {
                "mode": "manual", "unit_label": "shop", "unit_label_plural": "shops",
            }})),
            Some(before.version),
        )
        .await
        .unwrap();
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    let after = fx.service.pipeline(&cx, "sales").await.unwrap();
    assert_eq!(after.pricing, chosen.pricing);
    assert_eq!(after.version, chosen.version);
}

#[tokio::test]
async fn the_seed_creates_the_mockups_pipeline_once_and_a_second_run_changes_nothing() {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    // As a fresh database: the fixture's pipeline has the choice most tests need.
    sqlx::query(
        "UPDATE crm.pipeline SET value_mode = 'manual', unit_field_key = NULL, \
             unit_label = 'unit', unit_label_plural = 'units'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let cx = fx.cx(admin(1));
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    let first = counts(&fx).await;
    assert_eq!(first[..5], [12, 12, 17, 17, 17]);
    // The demo company types its deal values and counts seats.
    let rule = fx.service.pipeline(&cx, "sales").await.unwrap().pricing;
    assert_eq!(rule.mode, wrapt_crm_api::PricingMode::Manual);
    assert_eq!(rule.counted_field.unwrap().key, "seats");
    assert_eq!(rule.unit_label_plural, "seats");
    // Stages as in the mockup.
    let stages: Vec<(String, i64)> = sqlx::query_as(
        "SELECT s.key, count(*) FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id GROUP BY s.key ORDER BY s.key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        stages,
        [
            ("contacted".to_owned(), 2),
            ("demo".to_owned(), 2),
            ("inbound".to_owned(), 3),
            ("lost".to_owned(), 1),
            ("pilot".to_owned(), 2),
            ("won".to_owned(), 2),
        ]
    );
    // Tessellate AI is unowned, Orbital Freight lost for the stated reason.
    let owner: Option<uuid::Uuid> = fx
        .scalar("SELECT owner_id FROM crm.company WHERE name = 'Tessellate AI'")
        .await;
    assert_eq!(owner, None);
    let lost: Option<String> = fx
        .scalar("SELECT lost_reason FROM crm.deal WHERE status = 'lost'")
        .await;
    assert_eq!(lost.as_deref(), Some("Building in-house"));
    let company = fx.service.company(&cx, "C-8").await.unwrap();
    assert_eq!(company.name, "Northwind Logistics");
    assert_eq!(company.contacts.len(), 3);
    assert_eq!(company.custom["seats"], 240);
    assert_eq!(company.deal.unwrap().custom["pilot_start"], "2026-09-28");
    // Four next actions, as Tasks tasks.
    assert_eq!(script.created.lock().unwrap().len(), 4);
    let with_action: i64 = fx
        .scalar("SELECT count(*) FROM crm.deal WHERE next_action_task_id IS NOT NULL")
        .await;
    assert_eq!(with_action, 4);
    // No seeded company is flagged as a customer, and none names a company source.
    let flagged: i64 = fx
        .scalar("SELECT count(*) FROM crm.company WHERE custom ? 'existing_customer'")
        .await;
    assert_eq!(flagged, 0);
    let sources: i64 = fx
        .scalar("SELECT count(*) FROM crm.company WHERE source ILIKE '%quince%'")
        .await;
    assert_eq!(sources, 0);
    // Only fictional data.
    let domains: Vec<String> = sqlx::query_scalar("SELECT domain FROM crm.company_domain")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(domains.len(), 12);
    assert!(
        domains.iter().all(|d| d.ends_with(".example")),
        "{domains:?}"
    );
    let emails: Vec<String> = sqlx::query_scalar("SELECT email FROM crm.person_email")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(emails.iter().all(|e| e.ends_with(".example")), "{emails:?}");
    let websites: Vec<Option<String>> = sqlx::query_scalar("SELECT website FROM crm.company")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(
        websites.iter().flatten().all(|w| w.contains(".example")),
        "{websites:?}"
    );

    let updated = script.updated.lock().unwrap().len();
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    assert_eq!(counts(&fx).await, first);
    assert_eq!(script.created.lock().unwrap().len(), 4);
    assert_eq!(
        script.updated.lock().unwrap().len(),
        updated,
        "no task was touched"
    );
}

#[tokio::test]
async fn a_rerun_after_a_partial_seed_completes_it() {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    let cx = fx.cx(admin(1));
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    let whole = counts(&fx).await;
    // A run that died after creating a person but before attaching it.
    sqlx::query("DELETE FROM crm.affiliation WHERE person_id = (SELECT person_id FROM crm.person_email WHERE email = 'ana@quillstack.example')")
        .execute(fx.test.admin())
        .await
        .unwrap();
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    let after = counts(&fx).await;
    assert_eq!(after[0], whole[0]);
    assert_eq!(after[1], whole[1]);
    assert_eq!(
        after[2..5],
        whole[2..5],
        "the person came back, not a duplicate"
    );
}

/// The signal counts the development data must keep stable across reruns.
async fn signal_counts(fx: &Fx) -> [i64; 8] {
    [
        fx.count("timeline_item").await,
        fx.count("feed_event").await,
        fx.count("signal_fire").await,
        fx.count("product_account").await,
        fx.count("account_usage").await,
        fx.count("company_account").await,
        fx.count("revenue_customer").await,
        fx.scalar("SELECT count(*) FROM crm.timeline_item WHERE signal_rule_key IS NOT NULL")
            .await,
    ]
}

#[tokio::test]
async fn the_seed_feeds_signals_for_three_companies_once_and_a_second_run_changes_nothing() {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    let cx = fx.cx(admin(1));
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    let first = signal_counts(&fx).await;
    let kind = |k: &'static str| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT c.name FROM crm.timeline_item t JOIN crm.company c ON c.id = t.company_id \
                 WHERE t.kind = $1 GROUP BY c.name ORDER BY c.name",
            )
            .bind(k)
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
        }
    };
    // Web days and a buying signal; a linked account with usage and a pilot drop; a paying
    // customer with movements.
    assert_eq!(kind("web.day").await, ["Kestrel Robotics"]);
    assert_eq!(kind("product.week").await, ["Northwind Logistics"]);
    assert_eq!(kind("revenue.movement").await, ["Fernhill Studio"]);
    let rules: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.name, t.signal_rule_key FROM crm.timeline_item t JOIN crm.company c ON c.id = t.company_id \
         WHERE t.signal_rule_key IS NOT NULL ORDER BY 1, 2",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert!(
        rules.contains(&("Kestrel Robotics".into(), "web_buying_signal".into())),
        "{rules:?}"
    );
    assert!(
        rules.contains(&("Northwind Logistics".into(), "pilot_activity_drop".into())),
        "{rules:?}"
    );
    // The fictional product namespace and revenue source of the seed are `acme`.
    let accounts: Vec<String> = sqlx::query_scalar("SELECT namespace FROM crm.company_account")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(accounts, ["acme"]);
    let sources: Vec<(String, String)> =
        sqlx::query_as("SELECT source_id, source_label FROM crm.revenue_customer")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, [("acme".to_owned(), "Acme Cloud".to_owned())]);
    let link: (String, String) =
        sqlx::query_as("SELECT link_source, status FROM crm.company_account")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(link, ("auto".to_owned(), "linked".to_owned()));
    let mrr: Vec<(String, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT c.name, s.mrr_cents, s.mrr_currency FROM crm.company_summary s \
         JOIN crm.company c ON c.id = s.company_id WHERE s.mrr_cents IS NOT NULL",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(mrr.len(), 1);
    assert_eq!(
        (mrr[0].0.as_str(), mrr[0].2.as_deref()),
        ("Fernhill Studio", Some("USD"))
    );
    // Only fictional data.
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM crm.product_account")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(!names.is_empty());
    let domains: Vec<String> = sqlx::query_scalar("SELECT domain FROM crm.company_domain")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(
        domains.iter().all(|d| d.ends_with(".example")),
        "{domains:?}"
    );

    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    assert_eq!(signal_counts(&fx).await, first);
    // A rerun a week later, with the seeded days now old, adds nothing either.
    fx.clock.set("2026-11-04T12:00:00Z".parse().unwrap());
    wrapt_crm::seed(&fx.deps, &cx).await.unwrap();
    assert_eq!(signal_counts(&fx).await, first);
}

#[tokio::test]
async fn the_seed_raises_its_notices_through_the_normal_jobs() {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    wrapt_crm::seed(&fx.deps, &fx.cx(admin(1))).await.unwrap();
    let queued: i64 = fx
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.signal_deliver'")
        .await;
    assert!(
        queued >= 1,
        "the buying signal and the drop notify their owners"
    );
}
