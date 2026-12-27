//! The C12 provider (CC4 D14) for deals, and the CRM's facets of the Directory's people and
//! company documents (release R2 moved those documents to the Directory's provider; the documents
//! themselves are proved byte-equal in `wrapt-app`'s `search_results_equivalent`): the stage and
//! owner of a company, the role and company of a person, no documents for deleted deals, and
//! `list_ids` paging.

use serde_json::json;
use uuid::Uuid;
use wrapt_search_api::EntityDocs;

use crate::support::{Fx, cmd, member, pii_member};

async fn id_of(fx: &Fx, table: &'static str, number: i64) -> Uuid {
    let sql: &'static str = match table {
        "company" => "SELECT id FROM crm.company WHERE number = $1",
        "person" => "SELECT id FROM crm.person WHERE number = $1",
        _ => "SELECT id FROM crm.deal WHERE number = $1",
    };
    sqlx::query_scalar(sql)
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn docs(fx: &Fx, id: Uuid) -> Option<EntityDocs> {
    let provider = wrapt_crm::search_provider(fx.deps.db.clone());
    provider.documents(&fx.system_cx(), id).await.unwrap()
}

async fn world(fx: &Fx) {
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({
                "name": "Kestrel Robotics",
                "website": "https://kestrel-robotics.example",
                "domains": ["kestrel.example"],
                "owner_id": crate::support::user(2),
                "deal": {}
            })),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({
                "person": {"full_name": "Jonas Example", "emails": [
                    {"email": "jonas@kestrel-robotics.example"},
                    {"email": "j.example@kestrel.example"}
                ]},
                "title": "CTO"
            })),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_company_facets_are_the_stage_of_its_first_open_deal_and_its_owner() {
    let fx = Fx::new().await;
    world(&fx).await;
    let facets = wrapt_crm::search_facets(fx.deps.db.clone());
    let f = facets
        .organization(&fx.system_cx(), id_of(&fx, "company", 1).await)
        .await
        .unwrap();
    assert_eq!(f.stage_name.as_deref(), Some("Inbound"));
    assert_eq!(f.stage_key.as_deref(), Some("inbound"));
    assert_eq!(f.owner, Some(crate::support::user(2).as_uuid()));
    // A company the CRM does not know has none.
    let none = facets
        .organization(&fx.system_cx(), Uuid::now_v7())
        .await
        .unwrap();
    assert_eq!(
        none,
        wrapt_directory_api::OrganizationSearchFacets::default()
    );
}

#[tokio::test]
async fn a_deal_is_titled_by_its_company_with_the_stage_in_the_subtitle() {
    let fx = Fx::new().await;
    world(&fx).await;
    let d = docs(&fx, id_of(&fx, "deal", 1).await).await.unwrap();
    assert_eq!(d.reference.to_string(), "D-1");
    assert_eq!(d.kind, "deal");
    let doc = &d.docs[0];
    assert_eq!(doc.title, "Kestrel Robotics");
    assert_eq!(doc.subtitle.as_deref(), Some("Deal · Inbound"));
    assert_eq!(doc.facets["stage"], "inbound");
    assert_eq!(doc.facets["status"], "open");
    // The stage follows a move.
    fx.service
        .move_deal(
            &fx.cx(member(1)),
            "D-1",
            cmd(json!({"stage": "demo"})),
            None,
        )
        .await
        .unwrap();
    let d = docs(&fx, id_of(&fx, "deal", 1).await).await.unwrap();
    assert_eq!(d.docs[0].subtitle.as_deref(), Some("Deal · Demo"));
    assert!(d.source_version >= 2);
}

#[tokio::test]
async fn a_person_facets_are_the_role_at_the_first_affiliation_or_the_own_title() {
    let fx = Fx::new().await;
    world(&fx).await;
    let facets = wrapt_crm::search_facets(fx.deps.db.clone());
    let f = facets
        .person(&fx.system_cx(), id_of(&fx, "person", 1).await)
        .await
        .unwrap();
    assert_eq!(f.title.as_deref(), Some("CTO"));
    assert_eq!(f.company_name.as_deref(), Some("Kestrel Robotics"));
    // The own title is what shows when the role has none.
    fx.service
        .create_person(&fx.cx(member(1)), cmd(json!({"full_name": "Mara Example"})))
        .await
        .unwrap();
    sqlx::query("UPDATE crm.person SET title = 'Founder' WHERE number = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mara = facets
        .person(&fx.system_cx(), id_of(&fx, "person", 2).await)
        .await
        .unwrap();
    assert_eq!(mara.title.as_deref(), Some("Founder"));
    assert_eq!(mara.company_name, None);
}

#[tokio::test]
async fn deleted_deals_have_no_documents() {
    let fx = Fx::new().await;
    world(&fx).await;
    let deal = id_of(&fx, "deal", 1).await;
    assert!(docs(&fx, deal).await.is_some());
    fx.service
        .delete_company(&fx.cx(member(1)), "C-1", None)
        .await
        .unwrap();
    assert!(docs(&fx, deal).await.is_none());
    assert!(docs(&fx, Uuid::now_v7()).await.is_none());
}

#[tokio::test]
async fn list_ids_pages_each_kind_in_id_order_and_skips_gone_rows() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for name in ["Alpha Works", "Beta Works", "Gamma Works"] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
            .await
            .unwrap();
    }
    fx.service.delete_company(&cx, "C-2", None).await.unwrap();
    let provider = wrapt_crm::search_provider(fx.deps.db.clone());
    let sys = fx.system_cx();
    let first = provider.list_ids(&sys, "deal", None, 1).await.unwrap();
    assert_eq!(first.len(), 1);
    let rest = provider
        .list_ids(&sys, "deal", first.last().copied(), 10)
        .await
        .unwrap();
    assert_eq!(rest.len(), 1, "the deal of the deleted company is skipped");
    assert!(first[0] < rest[0]);
    // People and companies are the Directory's kinds since release R2.
    for kind in ["company", "person"] {
        assert!(
            provider
                .list_ids(&sys, kind, None, 10)
                .await
                .unwrap()
                .is_empty(),
            "{kind}"
        );
    }
    assert!(
        provider
            .list_ids(&sys, "task", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(provider.module(), "crm");
    assert_eq!(provider.kinds(), ["deal"]);
    assert_eq!(provider.prefixes(), ["D"]);
    assert!(provider.triggers().contains(&"crm.deal.stage_changed"));
    assert!(!provider.triggers().contains(&"crm.person.updated"));
}
