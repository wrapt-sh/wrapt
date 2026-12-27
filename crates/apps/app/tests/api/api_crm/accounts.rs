//! Product account links over HTTP (CC5 E1, D10): list, link and unlink by hand, and the accounts
//! on the company read.
use super::fixture::World;
use crate::support::MAYA;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::CompanyFact;

const ACCOUNTS: &str = "/api/v1/companies/{key}/accounts";
const ONE: &str = "/api/v1/companies/{key}/accounts/{account_ref}";

async fn account_known(w: &World, n: u32) {
    let fact: CompanyFact = serde_json::from_value(json!({
        "kind": "product_account", "fact_id": {"event_id": Uuid::now_v7()},
        "account": {"namespace": "quince", "account_id": format!("ws-{n}")}, "name": "Kestrel QA",
        "created": false, "admin_domains": [{"domain": "kestrel-robotics.example", "admins": 2}],
        "members": 5, "occurred_at": "2026-10-28T09:00:00Z",
    }))
    .unwrap();
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    feed.apply(&Ctx::system("crm.accounts.tests", w.t.clock.clone()), fact)
        .await
        .unwrap();
}

#[tokio::test]
async fn accounts_are_listed_linked_and_unlinked_over_http() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"}))
        .await;
    account_known(&w, 1).await;
    // The admin domains linked it on their own.
    let (s, list) = w
        .get(&w.tom, ACCOUNTS, "/api/v1/companies/C-1/accounts")
        .await;
    assert_eq!(s, 200, "{list}");
    assert_eq!(list[0]["account_ref"], "quince:ws-1");
    assert_eq!(list[0]["name"], "Kestrel QA");
    assert_eq!(
        (list[0]["link_source"].clone(), list[0]["status"].clone()),
        (json!("auto"), json!("linked"))
    );
    let (_, company) = w
        .get(&w.tom, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert_eq!(company["accounts"][0]["account_ref"], "quince:ws-1");

    // A member unlinks it by hand; the company read no longer lists it.
    let (s, body) = w
        .call(
            &w.tom,
            "DELETE",
            ONE,
            "/api/v1/companies/C-1/accounts/quince:ws-1",
            None,
        )
        .await;
    assert_eq!((s, &body), (204, &Value::Null));
    let (_, company) = w
        .get(&w.tom, "/api/v1/companies/{key}", "/api/v1/companies/C-1")
        .await;
    assert!(company["accounts"].as_array().unwrap().is_empty());
    let (_, list) = w
        .get(&w.tom, ACCOUNTS, "/api/v1/companies/C-1/accounts")
        .await;
    assert_eq!(list[0]["status"], "unlinked");

    // And links it back by hand.
    let (s, link) = w
        .call(
            &w.maya,
            "POST",
            ACCOUNTS,
            "/api/v1/companies/C-1/accounts",
            Some(json!({"account_ref": "quince:ws-1"})),
        )
        .await;
    assert_eq!(s, 200, "{link}");
    assert_eq!(
        (link["link_source"].clone(), link["status"].clone()),
        (json!("manual"), json!("linked"))
    );
    w.drain().await;
    assert_eq!(
        w.event_payloads("crm.company_account.linked").await.len(),
        2
    );

    // Bad input and unknown things.
    for bad in ["ws-1", "quince:", ""] {
        let (s, _) = w
            .call(
                &w.maya,
                "POST",
                ACCOUNTS,
                "/api/v1/companies/C-1/accounts",
                Some(json!({"account_ref": bad})),
            )
            .await;
        assert_eq!(s, 422, "{bad}");
    }
    let (s, _) = w
        .call(
            &w.maya,
            "POST",
            ACCOUNTS,
            "/api/v1/companies/C-9/accounts",
            Some(json!({"account_ref": "quince:ws-1"})),
        )
        .await;
    assert_eq!(s, 404);
    let (s, _) = w
        .call(
            &w.maya,
            "DELETE",
            ONE,
            "/api/v1/companies/C-1/accounts/quince:nope",
            None,
        )
        .await;
    assert_eq!(s, 404);
    let _ = MAYA;
}
