//! The Web company directory (DT5c task 10): names and stages of the companies the
//! caller may read, merged ids answered by their survivor.

use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::principal::{Principal, PrincipalKind, Role, ScopeSet};
use wrapt_crm_api::{CompanyDirectory, CrmError, Relationship};

use crate::support::{Fx, admin, cmd, member, user};

fn directory(fx: &Fx) -> Arc<dyn CompanyDirectory> {
    wrapt_crm::company_directory(fx.deps.clone())
}

async fn company(fx: &Fx, name: &str, website: &str, deal: bool) -> Uuid {
    let mut body = json!({"name": name, "website": website});
    if deal {
        body["deal"] = json!({});
    }
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap()
        .id
        .as_uuid()
}

fn token(n: u128, scopes: serde_json::Value) -> Principal {
    let scopes: ScopeSet = serde_json::from_value(scopes).unwrap();
    Principal::new(user(n), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
}

#[tokio::test]
async fn briefs_name_the_visible_companies_with_the_open_deals_stage_label() {
    let fx = Fx::new().await;
    let kestrel = company(&fx, "Kestrel Robotics", "kestrel-robotics.example", true).await;
    let northwind = company(&fx, "Northwind Logistics", "northwind.example", false).await;
    fx.service
        .move_deal(
            &fx.cx(member(1)),
            "D-1",
            cmd(json!({"stage": "demo"})),
            None,
        )
        .await
        .unwrap();
    let cx = fx.cx(member(2));
    // The order of the first asked id that names each company; duplicates and unknown ids are
    // dropped.
    let unknown = Uuid::now_v7();
    let briefs = directory(&fx)
        .company_briefs(&cx, &[northwind, unknown, kestrel, northwind])
        .await
        .unwrap();
    assert_eq!(briefs.len(), 2);
    assert_eq!(
        (
            briefs[0].id,
            briefs[0].key.as_str(),
            briefs[0].name.as_str()
        ),
        (northwind, "C-2", "Northwind Logistics")
    );
    assert_eq!(briefs[0].stage, None);
    assert_eq!(briefs[0].relationship, None);
    assert_eq!((briefs[1].id, briefs[1].key.as_str()), (kestrel, "C-1"));
    let stage = briefs[1].stage.clone().unwrap();
    assert_eq!((stage.key.as_str(), stage.label.as_str()), ("demo", "Demo"));
    assert_eq!(briefs[1].relationship, Some(Relationship::Prospect));
    assert!(
        directory(&fx)
            .company_briefs(&cx, &[])
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_restricted_company_is_omitted_for_a_caller_outside_its_acl() {
    let fx = Fx::new().await;
    let open = company(&fx, "Kestrel Robotics", "kestrel-robotics.example", true).await;
    let secret = company(&fx, "Larkspur Bank", "larkspur-bank.example", true).await;
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE id = $2",
    )
    .bind(user(3).as_uuid())
    .bind(secret)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let ids = [open, secret];
    let outsider = directory(&fx)
        .company_briefs(&fx.cx(member(2)), &ids)
        .await
        .unwrap();
    assert_eq!(outsider.iter().map(|b| b.id).collect::<Vec<_>>(), [open]);
    let insider = directory(&fx)
        .company_briefs(&fx.cx(member(3)), &ids)
        .await
        .unwrap();
    assert_eq!(insider.len(), 2);
}

#[tokio::test]
async fn a_token_needs_the_crm_read_scope_and_a_guest_gets_none() {
    let fx = Fx::new().await;
    let id = company(&fx, "Kestrel Robotics", "kestrel-robotics.example", true).await;
    let dir = directory(&fx);
    let without = fx.cx(token(2, json!(["tasks:read"])));
    assert!(
        dir.company_briefs(&without, &[id])
            .await
            .unwrap()
            .is_empty()
    );
    let with = fx.cx(token(2, json!(["crm:read"])));
    assert_eq!(dir.company_briefs(&with, &[id]).await.unwrap().len(), 1);
    let guest = fx.cx(crate::support::guest(5));
    assert!(dir.company_briefs(&guest, &[id]).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_merged_id_is_answered_by_its_survivor_once() {
    let fx = Fx::new().await;
    let survivor = company(&fx, "Kestrel Robotics", "kestrel-robotics.example", true).await;
    let loser = company(&fx, "Kestrel Robotics Ltd", "kestrel-ltd.example", false).await;
    fx.service
        .merge_company(&fx.cx(admin(1)), "C-2", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    let briefs = directory(&fx)
        .company_briefs(&fx.cx(member(2)), &[loser, survivor])
        .await
        .unwrap();
    assert_eq!(briefs.len(), 1);
    assert_eq!((briefs[0].id, briefs[0].key.as_str()), (survivor, "C-1"));
}

#[tokio::test]
async fn at_most_500_ids_and_a_disabled_crm_answers_disabled() {
    let fx = Fx::new().await;
    let dir = directory(&fx);
    let cx = fx.cx(member(2));
    let many: Vec<Uuid> = (0..501).map(|_| Uuid::now_v7()).collect();
    assert!(matches!(
        dir.company_briefs(&cx, &many).await,
        Err(CrmError::Invalid(_))
    ));
    assert!(
        dir.company_briefs(&cx, &many[..500])
            .await
            .unwrap()
            .is_empty()
    );
    fx.gate(false).await;
    assert!(matches!(
        dir.company_briefs(&cx, &many[..1]).await,
        Err(CrmError::Disabled)
    ));
}
