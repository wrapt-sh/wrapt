//! The Unmapped queue and manual links (plan DT7c D16, D17, task H3). Needs
//! `WRAPT_TEST_CLICKHOUSE_*`.

use serde_json::json;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_crm_api::MatchRule;
use wrapt_revenue_api::{AcceptSuggestion, LinkCustomer, RevenueError, RevenueMapping};

use crate::mapping::{
    CUS, CUS2, company_account, current, customer, nightly, rows, setup, state, suggestions,
};
use crate::support::{admin, agent, guest, member};

fn link(account: Option<&str>, company: Option<&str>) -> LinkCustomer {
    LinkCustomer {
        account_ref: account.map(str::to_owned),
        company_key: company.map(str::to_owned),
    }
}

#[tokio::test]
async fn the_queue_is_ordered_by_mrr_and_leaves_out_mapped_and_erased_customers() {
    let Some((w, src)) = setup("map_h3a").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    for (id, mrr) in [
        (CUS, 5_000),
        (CUS2, 90_000),
        ("cus_DT7cMap03", 20_000),
        ("cus_DT7cMap04", 70_000),
        ("cus_DT7cMap05", 80_000),
    ] {
        customer(
            &w,
            &src,
            id,
            json!({"name": format!("Name of {id}"), "email": "x@mail.example"}),
        )
        .await;
        state(&w, &src, id, mrr).await;
    }
    // Fully mapped: not in the queue. Account only: in the queue, with what is known. Erased: out.
    svc.link_customer(
        &maya,
        "quince",
        "cus_DT7cMap04",
        link(Some("quince:ws_4"), Some(&acme.key)),
    )
    .await
    .unwrap();
    svc.link_customer(
        &maya,
        "quince",
        "cus_DT7cMap03",
        link(Some("quince:ws_3"), None),
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, erased_at, salt) VALUES ($1, 'cus_DT7cMap05', now(), '\\x00'::bytea)")
        .bind(src.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    let list = svc.unmapped(&maya, None).await.unwrap();
    let order: Vec<&str> = list.items.iter().map(|i| i.customer_id.as_str()).collect();
    assert_eq!(order, vec![CUS2, "cus_DT7cMap03", CUS]);
    assert_eq!(list.items[0].mrr_cents, 90_000);
    assert_eq!(list.items[0].name.as_deref(), Some("Name of cus_DT7cMap02"));
    let partly = list.items[1].link.as_ref().unwrap();
    assert_eq!(partly.account_ref.as_deref(), Some("quince:ws_3"));
    assert_eq!(partly.account_method.as_deref(), Some("manual"));
    assert!(partly.company.is_none());
    assert_eq!(svc.unmapped(&maya, Some(1)).await.unwrap().items.len(), 1);
}

#[tokio::test]
async fn name_only_matches_are_suggestions_and_accepting_one_applies_it_as_manual() {
    let Some((w, src)) = setup("map_h3b").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    w.crm.set_domain("mail.example", None, MatchRule::FreeMail);
    customer(
        &w,
        &src,
        CUS,
        json!({"name": "Acme Robotics", "email": "ana@mail.example"}),
    )
    .await;
    state(&w, &src, CUS, 40_000).await;
    nightly(&w).await;
    // Free mail links nothing, the name matches a company: a suggestion, not a link.
    assert_eq!(current(&w, &src, CUS).await, None);
    let list = svc.unmapped(&maya, None).await.unwrap();
    let suggestion = &list.items[0].suggestions[0];
    assert_eq!(suggestion.reason, "name_match");
    assert_eq!(suggestion.company.as_ref().unwrap().key, "C-1");
    assert_eq!(suggestion.company.as_ref().unwrap().name, "Acme Robotics");
    let applied = svc
        .accept_suggestion(
            &maya,
            "quince",
            CUS,
            AcceptSuggestion {
                suggestion_id: suggestion.id,
            },
        )
        .await
        .unwrap();
    let link = applied.link.unwrap();
    assert_eq!(link.company.unwrap().key, acme.key);
    assert_eq!(link.company_method.as_deref(), Some("manual"));
    assert_eq!(suggestions(&w, &src, CUS).await[0].3, "accepted");
    // It left the queue (a company is set, but the account is still missing: it stays listed
    // without open candidates).
    let again = svc.unmapped(&maya, None).await.unwrap();
    assert!(again.items[0].suggestions.is_empty());
    // A second accept finds no open suggestion.
    assert_eq!(
        svc.accept_suggestion(
            &maya,
            "quince",
            CUS,
            AcceptSuggestion {
                suggestion_id: suggestion.id
            }
        )
        .await,
        Err(RevenueError::NotFound)
    );
    // A later nightly run does not undo the person's decision.
    w.crm.set_domain("other.example", None, MatchRule::NoMatch);
    nightly(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().3.as_deref(),
        Some("manual")
    );
    // The change was recorded as a person's.
    let (via, by): (String, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT created_via, created_by FROM revenue.customer_link WHERE stripe_customer_id = $1 AND valid_to IS NULL",
    )
    .bind(CUS)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(via, "suggestion");
    assert!(by.is_some());
}

#[tokio::test]
async fn a_manual_link_sets_account_and_company_and_unlink_returns_to_the_automatic_ones() {
    let Some((w, src)) = setup("map_h3c").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    w.crm.add_company("C-1", "Acme Robotics");
    w.crm.add_company("C-2", "Beta Labs");
    w.crm
        .set_domain("beta.example", Some("C-2"), MatchRule::DomainExact);
    customer(
        &w,
        &src,
        CUS,
        json!({"email": "ap@beta.example", "metadata": {"workspace_id": "ws_auto"}}),
    )
    .await;
    nightly(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().2.as_deref(),
        Some("C-2")
    );
    let set = svc
        .link_customer(&maya, "quince", CUS, link(Some("quince:ws_1"), Some("C-1")))
        .await
        .unwrap();
    let l = set.link.unwrap();
    assert_eq!(
        (l.account_ref.as_deref(), l.account_method.as_deref()),
        (Some("quince:ws_1"), Some("manual"))
    );
    assert_eq!(
        (
            l.company.unwrap().name.as_str(),
            l.company_method.as_deref()
        ),
        ("Acme Robotics", Some("manual"))
    );
    // The automatic methods cannot take it back, whatever the signals say.
    nightly(&w).await;
    assert_eq!(
        current(&w, &src, CUS).await.unwrap().0.as_deref(),
        Some("quince:ws_1")
    );
    // A second manual call setting only the company keeps the manual account.
    svc.link_customer(&maya, "quince", CUS, link(None, Some("C-2")))
        .await
        .unwrap();
    let cur = current(&w, &src, CUS).await.unwrap();
    assert_eq!(
        (cur.0.as_deref(), cur.2.as_deref()),
        (Some("quince:ws_1"), Some("C-2"))
    );
    // Unlink removes the manual parts; metadata and the resolver derive the link again.
    let back = svc
        .unlink_customer(&maya, "quince", CUS)
        .await
        .unwrap()
        .link
        .unwrap();
    assert_eq!(back.account_ref.as_deref(), Some("quince:ws_auto"));
    assert_eq!(back.account_method.as_deref(), Some("stripe_metadata"));
    assert_eq!(back.company_method.as_deref(), Some("crm_resolver_domain"));
    assert!(rows(&w, &src, CUS).await >= 3);
}

#[tokio::test]
async fn bad_input_and_unknown_things_are_refused() {
    let Some((w, src)) = setup("map_h3d").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    w.crm.add_company("C-1", "Acme Robotics");
    customer(&w, &src, CUS, json!({})).await;
    let invalid = |r: Result<_, RevenueError>| {
        matches!(
            r,
            Err::<wrapt_revenue_api::LinkResult, _>(RevenueError::Invalid(_))
        )
    };
    assert!(invalid(
        svc.link_customer(&maya, "quince", CUS, link(None, None))
            .await
    ));
    assert!(invalid(
        svc.link_customer(&maya, "quince", CUS, link(Some("no colon"), None))
            .await
    ));
    assert!(invalid(
        svc.link_customer(&maya, "quince", CUS, link(None, Some("C-99")))
            .await
    ));
    assert_eq!(
        svc.link_customer(&maya, "nope", CUS, link(Some("quince:ws_1"), None))
            .await,
        Err(RevenueError::NotFound)
    );
    assert_eq!(
        svc.link_customer(
            &maya,
            "quince",
            "cus_DT7cNobody",
            link(Some("quince:ws_1"), None)
        )
        .await,
        Err(RevenueError::NotFound)
    );
    assert_eq!(current(&w, &src, CUS).await, None);
}

#[tokio::test]
async fn agents_may_read_the_queue_but_never_write_and_classes_are_enforced() {
    let Some((w, src)) = setup("map_h3e").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    customer(&w, &src, CUS, json!({})).await;
    state(&w, &src, CUS, 1_000).await;
    let bot = w.cx(agent(
        &[Revenue],
        &["revenue:read", "revenue:write", "dc:revenue"],
    ));
    assert_eq!(svc.unmapped(&bot, None).await.unwrap().items.len(), 1);
    assert_eq!(
        svc.link_customer(&bot, "quince", CUS, link(Some("quince:ws_1"), None))
            .await,
        Err(RevenueError::Forbidden)
    );
    assert_eq!(
        svc.unlink_customer(&bot, "quince", CUS).await,
        Err(RevenueError::Forbidden)
    );
    assert_eq!(
        svc.accept_suggestion(
            &bot,
            "quince",
            CUS,
            AcceptSuggestion {
                suggestion_id: uuid::Uuid::now_v7()
            }
        )
        .await,
        Err(RevenueError::Forbidden)
    );
    assert_eq!(current(&w, &src, CUS).await, None);
    // Without the class it is its own 403; a guest does not see the module.
    let nobody = w.cx(member(&[]));
    assert_eq!(
        svc.unmapped(&nobody, None).await,
        Err(RevenueError::DataClassRequired)
    );
    let outsider = w.cx(guest(&[Revenue]));
    assert_eq!(
        svc.unmapped(&outsider, None).await,
        Err(RevenueError::NotFound)
    );
}

#[tokio::test]
async fn a_fully_mapped_customer_with_a_conflict_is_in_the_queue() {
    let Some((w, src)) = setup("map_m9").await else {
        return;
    };
    let acme = w.crm.add_company("C-1", "Acme Robotics");
    w.crm.add_company("C-2", "Beta Labs");
    w.crm
        .set_domain("beta.example", Some("C-2"), MatchRule::DomainExact);
    customer(
        &w,
        &src,
        CUS,
        json!({"email": "ap@beta.example", "metadata": {"workspace_id": "ws_1"}}),
    )
    .await;
    state(&w, &src, CUS, 5_000).await;
    company_account(&w, &acme, "quince:ws_1", true).await;
    nightly(&w).await;
    // Both sides are set (the account's company wins) and the resolver disagrees.
    let cur = current(&w, &src, CUS).await.unwrap();
    assert_eq!((cur.0.is_some(), cur.2.is_some()), (true, true));
    let svc = wrapt_revenue::service(w.deps.clone());
    let queue = svc.unmapped(&w.cx(admin(&[Revenue])), None).await.unwrap();
    let item = queue
        .items
        .iter()
        .find(|i| i.customer_id == CUS)
        .expect("the conflict reaches the Unmapped queue");
    assert_eq!(item.suggestions.len(), 1);
    assert!(item.suggestions[0].reason.starts_with("conflict:"));
}

#[tokio::test]
async fn a_company_link_while_the_crm_is_off_is_a_503_and_an_account_link_still_works() {
    let Some((w, src)) = setup("map_h3f").await else {
        return;
    };
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    w.crm.add_company("C-1", "Acme Robotics");
    customer(&w, &src, CUS, json!({})).await;
    w.crm.switch_off(true);
    assert_eq!(
        svc.link_customer(&maya, "quince", CUS, link(None, Some("C-1")))
            .await,
        Err(RevenueError::CrmUnavailable)
    );
    assert_eq!(
        svc.link_customer(&maya, "quince", CUS, link(Some("quince:ws_1"), Some("C-1")))
            .await,
        Err(RevenueError::CrmUnavailable)
    );
    assert_eq!(current(&w, &src, CUS).await, None);
    let set = svc
        .link_customer(&maya, "quince", CUS, link(Some("quince:ws_1"), None))
        .await
        .unwrap();
    assert_eq!(
        set.link.unwrap().account_ref.as_deref(),
        Some("quince:ws_1")
    );
}

/// Needs no ClickHouse: the CRM check runs before the customer is looked up.
#[tokio::test]
async fn a_company_key_while_the_crm_is_off_is_crm_unavailable_not_unknown_company() {
    let w = crate::support::World::new().await;
    w.bare_source("quince").await;
    let svc = wrapt_revenue::service(w.deps.clone());
    let maya = w.cx(admin(&[Revenue]));
    w.crm.add_company("C-1", "Acme Robotics");
    w.crm.switch_off(true);
    assert_eq!(
        svc.link_customer(&maya, "quince", CUS, link(None, Some("C-1")))
            .await,
        Err(RevenueError::CrmUnavailable)
    );
    // An account alone does not touch the CRM: it gets past the CRM check (the customer is
    // unknown here, so it is not found).
    assert_eq!(
        svc.link_customer(&maya, "quince", CUS, link(Some("quince:ws_1"), None))
            .await,
        Err(RevenueError::NotFound)
    );
}
