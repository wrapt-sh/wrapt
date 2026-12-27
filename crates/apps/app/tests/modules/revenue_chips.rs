//! The company chips of Revenue's customer lists read their names from the real CRM in one call
//! whatever the number of mapped companies (performance plan PF-14). No ClickHouse: the chips are
//! read from the links and the CRM, which is the part that cost a CRM company read per customer.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::integrations::Api;
use support::{MAYA, session_cx};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_testkit::statements;

const SOURCE: &str = "demo";

/// The session of MAYA holding `dc:revenue`, as every Revenue read needs.
fn reader(api: &Api) -> wrapt_core::Ctx {
    use wrapt_core::principal::{DataClass, DataClassSet};
    let cx = session_cx(&api.t, MAYA, Role::Admin, 60);
    wrapt_core::Ctx::builder(
        wrapt_core::actor::Actor::User { user_id: MAYA },
        cx.principal()
            .clone()
            .with_data_classes(DataClassSet::from_iter([DataClass::Revenue])),
        api.t.clock.clone(),
    )
    .build()
    .unwrap()
}

async fn company(api: &Api, n: usize) {
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/companies",
            Some(&json!({"name": format!("Chip Company {n} Example"), "website": format!("chip{n}.example")})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
}

async fn customers(api: &Api, source: Uuid, from: usize, count: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for n in from..from + count {
        let customer = format!("cus_chip{n}");
        sqlx::query(
            "INSERT INTO revenue.customer_link (id, source_id, stripe_customer_id, company_id, \
               company_key, company_method) VALUES ($1, $2, $3, $4, $5, 'manual')",
        )
        .bind(Uuid::now_v7())
        .bind(source)
        .bind(&customer)
        .bind(Uuid::now_v7())
        .bind(format!("C-{n}"))
        .execute(api.t.test.admin())
        .await
        .unwrap();
        out.push((SOURCE.to_owned(), customer));
    }
    out
}

#[tokio::test]
async fn chips_cost_the_same_statements_for_three_and_thirty_companies() {
    let api = Api::new(&[]).await;
    for n in 1..=33 {
        company(&api, n).await;
    }
    let source = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, \
           currency, reporting_timezone, project_id) \
         VALUES ($1, $2, 'Demo billing', $3, 'acct_Chips', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(source)
    .bind(SOURCE)
    .bind(Uuid::now_v7())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    let few = customers(&api, source, 1, 3).await;
    let many = customers(&api, source, 4, 30).await;

    let service = wrapt_app::revenue_service(&api.t.app.platform);
    let cx = reader(&api);
    let run = |asked: &[(String, String)]| {
        let (service, cx) = (&service, &cx);
        let asked = asked.to_vec();
        async move {
            let capture = statements::capture();
            let chips = service.company_chips(cx, &asked).await.unwrap();
            let log: Vec<String> = capture
                .finish()
                .into_iter()
                .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
                .collect();
            (chips, log)
        }
    };
    run(&few).await; // warm the pool
    let (few_chips, few_log) = run(&few).await;
    let (many_chips, many_log) = run(&many).await;
    assert_eq!(few_chips.len(), 3);
    assert_eq!(many_chips.len(), 30);
    for ((_, customer), chip) in few_chips.iter().chain(&many_chips) {
        let n: usize = customer.trim_start_matches("cus_chip").parse().unwrap();
        assert_eq!(chip.key, format!("C-{n}"));
        assert_eq!(chip.name, format!("Chip Company {n} Example"));
    }
    assert_eq!(few_log.len(), many_log.len(), "statements");
    assert_eq!(
        statements::begin_count(&few_log),
        statements::begin_count(&many_log),
        "transactions"
    );
}

/// While Revenue still stores a merged key (before the `crm_merged` consumer repoints it), the
/// chip keeps the requested key and shows the survivor's name, as the per-company reads did.
#[tokio::test]
async fn a_merged_key_still_shows_the_survivors_name_under_the_requested_key() {
    let api = Api::new(&[]).await;
    company(&api, 1).await;
    company(&api, 2).await;
    sqlx::query(
        "UPDATE crm.company SET status = 'merged', \
           merged_into_id = (SELECT id FROM crm.company WHERE number = 1) WHERE number = 2",
    )
    .execute(api.t.test.admin())
    .await
    .unwrap();
    let source = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, \
           currency, reporting_timezone, project_id) \
         VALUES ($1, $2, 'Demo billing', $3, 'acct_Chips', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(source)
    .bind(SOURCE)
    .bind(Uuid::now_v7())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    // Customers 1 and 2 are linked to C-1 and to the merged C-2.
    let asked = customers(&api, source, 1, 2).await;
    let service = wrapt_app::revenue_service(&api.t.app.platform);
    let cx = reader(&api);
    let chips = service.company_chips(&cx, &asked).await.unwrap();
    let merged = &chips[&asked[1]];
    assert_eq!(merged.key, "C-2");
    assert_eq!(merged.name, "Chip Company 1 Example");
    let survivor = &chips[&asked[0]];
    assert_eq!(
        (survivor.key.as_str(), survivor.name.as_str()),
        ("C-1", "Chip Company 1 Example")
    );
}

/// The test seam reads under the same check as the other Revenue reads: the module gate, then
/// the scope and the `dc:revenue` class.
#[tokio::test]
async fn chips_need_the_revenue_class_and_an_enabled_module_like_the_other_reads() {
    use wrapt_core::Ctx;
    use wrapt_core::principal::{DataClass, DataClassSet};
    use wrapt_revenue_api::RevenueError;
    let api = Api::new(&[]).await;
    let service = wrapt_app::revenue_service(&api.t.app.platform);
    let cx = session_cx(&api.t, MAYA, Role::Admin, 60);
    let asked = vec![(SOURCE.to_owned(), "cus_none".to_owned())];
    // No class: refused, as `customers` and the rest are.
    assert_eq!(
        service.company_chips(&cx, &asked).await.unwrap_err(),
        RevenueError::DataClassRequired
    );
    // Even an empty batch is checked.
    assert_eq!(
        service.company_chips(&cx, &[]).await.unwrap_err(),
        RevenueError::DataClassRequired
    );
    // An authorized caller reads.
    let allowed = Ctx::builder(
        wrapt_core::actor::Actor::User { user_id: MAYA },
        cx.principal()
            .clone()
            .with_data_classes(DataClassSet::from_iter([DataClass::Revenue])),
        api.t.clock.clone(),
    )
    .build()
    .unwrap();
    assert!(
        service
            .company_chips(&allowed, &asked)
            .await
            .unwrap()
            .is_empty()
    );
    // A disabled module answers Disabled to everyone.
    let value = json!({"all": false, "groups": [], "users": [], "percentage": 0});
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('revenue.enabled', $1, 1, $2, now())",
    )
    .bind(value)
    .bind(json!({"type": "user", "user_id": MAYA}))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    api.t.app.platform.settings.load().await.unwrap();
    assert_eq!(
        service.company_chips(&allowed, &asked).await.unwrap_err(),
        RevenueError::Disabled
    );
}

/// With the CRM plugin on but its `crm.enabled` kill switch off, a manual link with a company key
/// of an existing company answers `crm_unavailable`, not "No such CRM company".
#[tokio::test]
async fn a_manual_company_link_answers_crm_unavailable_when_the_crm_kill_switch_is_off() {
    use wrapt_revenue_api::{LinkCustomer, RevenueError, RevenueMapping};
    let api = Api::new(&[]).await;
    company(&api, 1).await;
    sqlx::query(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, \
           currency, reporting_timezone, project_id) \
         VALUES ($1, $2, 'Demo billing', $3, 'acct_Chips', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(SOURCE)
    .bind(Uuid::now_v7())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('crm.enabled', $1, 1, $2, now()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1",
    )
    .bind(json!({"all": false, "groups": [], "users": [], "percentage": 0}))
    .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
    .execute(api.t.test.admin())
    .await
    .unwrap();
    api.t.app.platform.settings.load().await.unwrap();
    let service = wrapt_app::revenue_service(&api.t.app.platform);
    let answer = service
        .link_customer(
            &reader(&api),
            SOURCE,
            "cus_chip1",
            LinkCustomer {
                account_ref: None,
                company_key: Some("C-1".to_owned()),
            },
        )
        .await;
    assert_eq!(answer, Err(RevenueError::CrmUnavailable));
}
