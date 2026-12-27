//! The authorization helper every service method uses (plan D2, PRD-09 section 11).

#[allow(non_upper_case_globals)]
const CrmPii: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::CrmPii;

#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_revenue::{Need, authorize, can_see_customer_pii};
use wrapt_revenue_api::RevenueError::{DataClassRequired, Forbidden, NotFound};

use crate::support::{admin, agent, guest, member};

#[test]
fn a_member_needs_the_data_class_and_the_scope() {
    assert_eq!(authorize(&member(&[Revenue]), Need::Read), Ok(()));
    assert_eq!(authorize(&member(&[Revenue]), Need::Write), Ok(()));
    assert_eq!(authorize(&member(&[Revenue]), Need::Admin), Err(Forbidden));
    // The class is its own 403, not a hidden module.
    for need in [Need::Read, Need::Write] {
        assert_eq!(authorize(&member(&[]), need), Err(DataClassRequired));
        assert_eq!(authorize(&member(&[CrmPii]), need), Err(DataClassRequired));
    }
}

#[test]
fn revenue_admins_are_org_admins_holding_the_class() {
    assert_eq!(authorize(&admin(&[Revenue]), Need::Admin), Ok(()));
    assert_eq!(authorize(&admin(&[]), Need::Admin), Err(DataClassRequired));
    assert_eq!(authorize(&admin(&[]), Need::Read), Err(DataClassRequired));
}

#[test]
fn guests_are_refused_even_with_the_class() {
    for need in [Need::Read, Need::Write, Need::Admin] {
        assert_eq!(authorize(&guest(&[Revenue]), need), Err(NotFound));
        assert_eq!(authorize(&guest(&[]), need), Err(NotFound));
    }
}

#[test]
fn an_agent_needs_the_scope_and_the_class_scope() {
    let read = agent(&[Revenue], &["revenue:read", "dc:revenue"]);
    assert_eq!(authorize(&read, Need::Read), Ok(()));
    assert_eq!(authorize(&read, Need::Write), Err(Forbidden));
    assert_eq!(authorize(&read, Need::Admin), Err(Forbidden));
    let write = agent(&[Revenue], &["revenue:write", "dc:revenue"]);
    assert_eq!(authorize(&write, Need::Write), Ok(()));
    assert_eq!(authorize(&write, Need::Admin), Err(Forbidden));
    // The token does not carry dc:revenue: the held class is cut away.
    let no_class = agent(&[Revenue], &["revenue:read"]);
    assert_eq!(authorize(&no_class, Need::Read), Err(DataClassRequired));
    // Another module's scope does not reach Revenue at all.
    let other = agent(&[Revenue], &["crm:read", "dc:revenue"]);
    assert_eq!(authorize(&other, Need::Read), Err(NotFound));
}

#[test]
fn customer_emails_and_addresses_need_both_classes() {
    assert!(can_see_customer_pii(&member(&[Revenue, CrmPii])));
    assert!(!can_see_customer_pii(&member(&[Revenue])));
    assert!(!can_see_customer_pii(&member(&[CrmPii])));
    let token = agent(&[Revenue, CrmPii], &["revenue:read", "dc:revenue"]);
    assert!(!can_see_customer_pii(&token), "the token lacks dc:crm.pii");
    let both = agent(
        &[Revenue, CrmPii],
        &["revenue:read", "dc:revenue", "dc:crm.pii"],
    );
    assert!(can_see_customer_pii(&both));
}

#[test]
fn the_catalog_needs_the_scope_but_no_data_class() {
    assert_eq!(authorize(&member(&[]), Need::Catalog), Ok(()));
    assert_eq!(authorize(&admin(&[]), Need::Catalog), Ok(()));
    // A token with revenue:read only (no dc:revenue scope) reads the catalog and nothing else.
    let token = agent(&[Revenue], &["revenue:read"]);
    assert_eq!(authorize(&token, Need::Catalog), Ok(()));
    assert_eq!(authorize(&token, Need::Read), Err(DataClassRequired));
    // The module does not exist for a guest, another module's token or a token without the scope.
    assert_eq!(authorize(&guest(&[]), Need::Catalog), Err(NotFound));
    let other = agent(&[Revenue], &["crm:read", "dc:revenue"]);
    assert_eq!(authorize(&other, Need::Catalog), Err(NotFound));
    let no_read = agent(&[Revenue], &["dc:revenue"]);
    assert_eq!(authorize(&no_read, Need::Catalog), Err(NotFound));
}
