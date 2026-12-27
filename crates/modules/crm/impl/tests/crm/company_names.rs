//! `CrmService::company_names` (PF-14): the names of many companies by key in one statement,
//! under the visibility of `company`, a merged key answered by its survivor.

use serde_json::json;
use wrapt_crm_api::{CompanyBrief, CrmError};
use wrapt_testkit::statements;

use crate::support::{Fx, admin, cmd, member, user};

async fn company(fx: &Fx, n: usize) -> String {
    let body =
        json!({"name": format!("Fictional Company {n}"), "website": format!("co{n}.example")});
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap()
        .key
}

/// What a loop of `company` answers, as briefs.
async fn looped(fx: &Fx, cx: &wrapt_core::Ctx, keys: &[String]) -> Vec<CompanyBrief> {
    let mut out: Vec<CompanyBrief> = Vec::new();
    for key in keys {
        if let Ok(c) = fx.service.company(cx, key).await
            && !out.iter().any(|b| {
                b.redirected_from.as_ref().unwrap_or(&b.key)
                    == c.redirected_from.as_ref().unwrap_or(&c.key)
            })
        {
            out.push(CompanyBrief {
                id: c.id.as_uuid(),
                key: c.key,
                name: c.name,
                stage: None,
                relationship: None,
                redirected_from: c.redirected_from,
            });
        }
    }
    out
}

#[tokio::test]
async fn names_equal_a_loop_of_company_and_cost_the_same_for_one_and_many() {
    let fx = Fx::new().await;
    let mut keys = Vec::new();
    for n in 0..25 {
        keys.push(company(&fx, n).await);
    }
    // A merged company is answered by its survivor; a restricted one is invisible to member 2.
    fx.service
        .merge_company(
            &fx.cx(admin(1)),
            &keys[24],
            cmd(json!({"into": keys[0]})),
            None,
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] \
         WHERE number = 5",
    )
    .bind(user(3).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();

    let cx = fx.cx(member(2));
    let mut asked = keys.clone();
    asked.push(keys[3].clone()); // a duplicate
    asked.push("C-9999".to_owned()); // unknown
    asked.push("not a key".to_owned());
    let names = fx.service.company_names(&cx, &asked).await.unwrap();
    assert_eq!(names, looped(&fx, &cx, &asked).await);
    assert_eq!(names.len(), 24, "25 minus the restricted one");
    assert!(names.iter().all(|b| b.key != "C-5" && b.key != "C-25"));
    // The merged key is answered by the survivor and keeps the key that was asked for.
    let merged = names
        .iter()
        .find(|b| b.redirected_from.as_deref() == Some("C-25"))
        .unwrap();
    assert_eq!(merged.key, "C-1");

    let count = |keys: Vec<String>| {
        let (fx, cx) = (&fx, &cx);
        async move {
            let capture = statements::capture();
            fx.service.company_names(cx, &keys).await.unwrap();
            let stmts: Vec<String> = capture
                .finish()
                .into_iter()
                .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
                .collect();
            (stmts.len(), statements::begin_count(&stmts))
        }
    };
    count(keys[..1].to_vec()).await; // warm the pool
    let one = count(keys[..1].to_vec()).await;
    let many = count(keys.clone()).await;
    assert_eq!(one, many);
    assert_eq!(one.1, 1);
    assert!(fx.service.company_names(&cx, &[]).await.unwrap().is_empty());
}

#[tokio::test]
async fn guests_get_nothing_and_a_disabled_crm_answers_disabled() {
    let fx = Fx::new().await;
    let key = company(&fx, 1).await;
    let guest = fx.cx(crate::support::guest(5));
    assert!(
        fx.service
            .company_names(&guest, std::slice::from_ref(&key))
            .await
            .unwrap()
            .is_empty()
    );
    fx.gate(false).await;
    assert!(matches!(
        fx.service
            .company_names(&fx.cx(member(2)), std::slice::from_ref(&key))
            .await,
        Err(CrmError::Disabled)
    ));
}

/// An agent whose grant is limited to the companies `ids` (ADR-0009 `resource_limit`).
fn limited_agent(fx: &Fx, ids: &[(uuid::Uuid, &str)]) -> wrapt_core::Ctx {
    use wrapt_core::actor::AgentKind;
    use wrapt_core::agent::{LimitedEntity, ResourceLimit};
    let (actor, mut principal) = crate::support::agent(1, AgentKind::Thread, false);
    let limit = ResourceLimit::new(ids.iter().map(|(id, key)| LimitedEntity {
        module: "crm".to_owned(),
        id: *id,
        reference: key.parse().unwrap(),
    }));
    let scope = principal.agent.take().unwrap().with_resource_limit(limit);
    principal.agent = Some(scope);
    wrapt_core::Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_resource_limited_grant_sees_its_company_in_one_call_as_company_does() {
    let fx = Fx::new().await;
    let mut ids = Vec::new();
    for n in 0..2 {
        let body =
            json!({"name": format!("Fictional Company {n}"), "website": format!("co{n}.example")});
        let c = fx
            .service
            .create_company(&fx.cx(member(1)), cmd(body))
            .await
            .unwrap();
        ids.push((c.id.as_uuid(), c.key));
    }
    let cx = limited_agent(&fx, &[(ids[0].0, &ids[0].1)]);
    let keys: Vec<String> = ids.iter().map(|(_, k)| k.clone()).collect();
    let names = fx.service.company_names(&cx, &keys).await.unwrap();
    assert_eq!(names, looped(&fx, &cx, &keys).await);
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].key, ids[0].1);
}
